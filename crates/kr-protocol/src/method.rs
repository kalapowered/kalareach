//! The method registry: one exhaustive authority entry per method.
//!
//! [`REGISTRY`] is the table section 23 requires. Every method in the method-groups table has
//! exactly one entry, and [`decide`] denies anything that is not listed. The table above the
//! registry is the minimum public surface, not permission to invent an unaudited effect under an
//! existing name.
//!
//! Reading an entry:
//!
//! * `effect` — read or write.
//! * `ingress` — the only ingress classes that may reach the method. An ingress class that is not
//!   listed is denied whatever rights the caller holds.
//! * `rights` — everything the actor must present, intersected. An empty list means scoped read
//!   authority and nothing more: a valid, unexpired, unrevoked grant covering the named
//!   environment and resource. Entries whose condition is not `always` apply only when that
//!   condition holds, which is how a pair of mutually exclusive conditions expresses a choice.
//! * `selectors` — the resources the request names and the host resolves before the check.
//! * `history` — how the shared host-side history filter applies to the result.
//! * `capability` — which capability evidence is required, and which revision it is bound to.
//! * `freshness` — which freshness context the request carries.
//! * `confirmation` — whether a fresh owner confirmation is required.
//! * `idempotency` — how a repeated request is resolved.

use core::fmt;
use core::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize};

use crate::actor::ActorIngress;
use crate::authority::RequiredAuthority::{self, *};
use crate::authority::RevisionBinding::{self, *};
use crate::authority::RightCondition::{self, *};
use crate::authority::{
    AuthorityDecision, CapabilityRequirement, ConfirmationRequirement, DenialReason, EffectClass,
    FreshnessRequirement, HistoryFilter, IdempotencyBehaviour, MethodEntry, RequiredRight,
    ResourceSelectorKind,
};
use crate::rights::ActionRight::{self, *};

/// The version of one method's schema.
///
/// Mutation schemas are closed for the negotiated version: an unknown field rejects rather than
/// being stripped. Read-only metadata may add explicitly optional ignored fields.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct MethodVersion(pub u16);

impl MethodVersion {
    /// Version 1, the only version this build implements.
    pub const V1: Self = Self(1);
}

impl fmt::Display for MethodVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// Maximum length in bytes of a method name on the wire.
pub const MAX_METHOD_NAME_LEN: usize = 64;

/// A method name as it arrives on the wire.
///
/// The envelope accepts any well-formed name so the host can answer an unknown method with a
/// correlated error instead of failing to parse the request. [`MethodName::method`] resolves it
/// against the registry; an unresolved name is denied.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct MethodName(String);

/// A method name that is empty, too long or not in the permitted shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodNameError;

impl fmt::Display for MethodNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "a method name is 1 to 64 bytes of lower-case ASCII letters, digits, '_' and '.'",
        )
    }
}

impl std::error::Error for MethodNameError {}

impl MethodName {
    /// Validates and wraps a method name.
    ///
    /// # Errors
    ///
    /// Returns [`MethodNameError`] when the name is empty, longer than
    /// [`MAX_METHOD_NAME_LEN`] bytes, or contains a character outside `[a-z0-9_.]`.
    pub fn new(value: impl Into<String>) -> Result<Self, MethodNameError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_METHOD_NAME_LEN {
            return Err(MethodNameError);
        }
        if !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
        }) {
            return Err(MethodNameError);
        }
        if value.starts_with('.') || value.ends_with('.') || value.contains("..") {
            return Err(MethodNameError);
        }
        Ok(Self(value))
    }

    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Resolves the name against the registry.
    #[must_use]
    pub fn method(&self) -> Option<Method> {
        Method::from_wire(&self.0)
    }
}

impl From<Method> for MethodName {
    fn from(value: Method) -> Self {
        Self(value.as_str().to_owned())
    }
}

impl fmt::Display for MethodName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for MethodName {
    type Err = MethodNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for MethodName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::new(text).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for MethodName {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MethodName".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::MethodName".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_METHOD_NAME_LEN,
            "pattern": "^[a-z0-9_]+(\\.[a-z0-9_]+)*$",
            "description": "A method name. A name that is not in the registry is denied."
        })
    }
}

/// The method groups of section 23.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MethodGroup {
    /// Host and environment.
    HostAndEnvironment,
    /// Pairing.
    Pairing,
    /// Devices.
    Devices,
    /// Plugin catalogues.
    PluginCatalogues,
    /// Plugins.
    Plugins,
    /// Plugin actions.
    PluginActions,
    /// Question source, reachable only over private IPC.
    QuestionSource,
    /// Question user interface.
    QuestionUserInterface,
    /// Skill setup.
    SkillSetup,
    /// Sessions.
    Sessions,
    /// Attachments.
    Attachments,
    /// Input.
    Input,
    /// Root integration, reachable only over private IPC.
    RootIntegration,
    /// Shell launch.
    ShellLaunch,
    /// Agent state.
    AgentState,
    /// Agent mutations.
    AgentMutations,
    /// Drafts and media.
    DraftsAndMedia,
    /// Project repositories.
    ProjectRepositories,
    /// Workspaces.
    Workspaces,
    /// Changes and diffs.
    ChangesAndDiffs,
    /// Review and attention.
    ReviewAndAttention,
    /// Pending action control.
    PendingActionControl,
    /// Owner confirmation.
    OwnerConfirmation,
    /// State recovery.
    StateRecovery,
    /// Sharing.
    Sharing,
    /// Services.
    Services,
    /// Voice.
    Voice,
    /// Automation.
    Automation,
}

const fn req(right: ActionRight) -> RequiredRight {
    RequiredRight::right(right)
}

const fn req_when(right: ActionRight, when: RightCondition) -> RequiredRight {
    RequiredRight::right_when(right, when)
}

const fn basis(authority: RequiredAuthority) -> RequiredRight {
    RequiredRight::basis(authority)
}

const fn basis_when(authority: RequiredAuthority, when: RightCondition) -> RequiredRight {
    RequiredRight::basis_when(authority, when)
}

const fn cap(capability_id: &'static str, revision: RevisionBinding) -> CapabilityRequirement {
    CapabilityRequirement::Required {
        capability_id,
        revision,
    }
}

const fn keyed(key: &'static str) -> IdempotencyBehaviour {
    IdempotencyBehaviour::Keyed { key }
}

const fn compare_and_swap(against: &'static str) -> IdempotencyBehaviour {
    IdempotencyBehaviour::CompareAndSwap { against }
}

const NO_CAPABILITY: CapabilityRequirement = CapabilityRequirement::None;
const READ: IdempotencyBehaviour = IdempotencyBehaviour::IdempotentRead;
const ACTION: IdempotencyBehaviour = IdempotencyBehaviour::ActionDeduplicated;
const STREAM: IdempotencyBehaviour = IdempotencyBehaviour::OrderedStream;

macro_rules! methods {
    ($(
        $variant:ident = $name:literal, $group:ident,
        effect: $effect:ident,
        ingress: [$($ingress:ident),* $(,)?],
        rights: [$($right:expr),* $(,)?],
        selectors: [$($selector:ident),* $(,)?],
        history: $history:ident,
        capability: $capability:expr,
        freshness: $freshness:ident,
        confirmation: $confirmation:ident,
        idempotency: $idempotency:expr,
        doc: $doc:literal;
    )+) => {
        /// Every method in the section 23 method-groups table.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        pub enum Method {
            $(
                #[doc = $doc]
                #[serde(rename = $name)]
                $variant,
            )+
        }

        impl Method {
            /// Every method, in registry order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// Returns the stable wire name.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// Returns the method for a wire name.
            #[must_use]
            pub fn from_wire(value: &str) -> Option<Self> {
                match value {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// Returns the group this method belongs to.
            #[must_use]
            pub const fn group(self) -> MethodGroup {
                match self {
                    $(Self::$variant => MethodGroup::$group,)+
                }
            }
        }

        /// One exhaustive authority entry per method.
        ///
        /// Entries are in the order of the section 23 method-groups table, and
        /// `REGISTRY[method as usize]` is that method's entry.
        pub static REGISTRY: &[MethodEntry] = &[
            $(MethodEntry {
                method: Method::$variant,
                name: $name,
                group: MethodGroup::$group,
                version: MethodVersion::V1,
                effect: EffectClass::$effect,
                ingress: &[$(ActorIngress::$ingress,)*],
                required_rights: &[$($right,)*],
                resource_selectors: &[$(ResourceSelectorKind::$selector,)*],
                history_filter: HistoryFilter::$history,
                capability: $capability,
                freshness: FreshnessRequirement::$freshness,
                confirmation: ConfirmationRequirement::$confirmation,
                idempotency: $idempotency,
                summary: $doc,
            },)+
        ];
    };
}

methods! {
    // ----- Host and environment -------------------------------------------------------------
    HostInfo = "host.info", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Host build and boot identity, protocol version, session count and admission limit, the defaults for a new session, sleep inhibition, the machine group, where privacy mode stands and the version of the protocol package the host was built from.";

    EnvironmentList = "environment.list", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The environments this actor's grant admits.";

    EnvironmentCapabilities = "environment.capabilities", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "What one environment can currently do. Capability evidence, never authority.";

    EnvironmentCapabilitiesCheck = "environment.capabilities.check", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Perform the disclosed desktop checks in a session's own worker, at the host itself: \
          read a file the person authorised, take a screen image, find an accessible element \
          and start an application. They run once, after the person has been shown what each \
          one does, and the answer says that they are running. Their findings reach \
          `environment.capabilities`, which never performs them.";

    HostDoctor = "host.doctor", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Host diagnostics with credentials redacted.";

    EnvironmentEnrol = "environment.enrol", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Record an enrolled WSL, container, SSH or paired environment: its platform identity, its operating-system user and the absolute path of the helper installed there.";

    EnvironmentForget = "environment.forget", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove one enrolled environment and its cached inventory row.";

    EnvironmentInventory = "environment.inventory", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The owner-approved cached inventory of enrolled environments. It reports what was last observed and starts nothing.";

    EnvironmentRefresh = "environment.refresh", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Observe one enrolled environment now, and start it when the request asks for that.";

    DeliveryDestinationConfigure = "delivery.destination.configure", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Create or replace an external notification destination: a webhook, Slack, Discord, \
          Telegram or email, with where it sends, whether it deduplicates by an identifier, and \
          the grant whose authority the content is intersected with. The grant has to stand, a \
          paired device's identifier is not one a destination takes, and a service that sends \
          with a credential is configured with it in the request, or with one kept earlier \
          with delivery.destination.secret.set.";

    DeliveryDestinationRemove = "delivery.destination.remove", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove a notification destination, and the credential kept for it. What was queued \
          for it and not sent is taken back, and the answer says how much, and how many attempts \
          were under way and can still arrive. Removing a paired device's destination ends its \
          delivery and owes the gateway a revocation of the device's authorisation, as unpairing \
          does, without unpairing the device.";

    DeliveryDestinationList = "delivery.destination.list", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List the notification destinations that have a rule: a paired device's and the ones \
          the owner configured, each with where it sends, the grant it is told under and whether \
          it is in force. A removed destination is not listed. It carries no credential kept in \
          the secret store, and does not say whether one is kept. A webhook's address is given \
          without its query and fragment, but its path is given as it was configured, and a \
          path can carry a token its owner put there.";

    DeliveryDestinationSecretSet = "delivery.destination.secret.set", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Keep the credential an external notification destination sends with in this host's \
          secret store, under the destination's identifier. It is never answered back, and it \
          goes when the destination does.";

    NetworkProxyLoginSet = "network.proxy_login.set", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("The daemon keeps no record of the request. Asked \
                                            again, it keeps the login the request names, in \
                                            place of any login kept since, and gives the same \
                                            answer when it succeeds."),
    doc: "Keep a login for the given proxy in this host's secret store. No method answers it \
          back or reads it. The daemon sends it from its next start, and only while \
          network.proxy_url names that proxy.";

    NetworkProxyLoginClear = "network.proxy_login.clear", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("The daemon keeps no record of the request. Asked \
                                            again, it removes any login kept since, or finds \
                                            nothing to remove, and gives the same answer when \
                                            it succeeds."),
    doc: "Remove the proxy login kept in this host's secret store. The daemon that is running \
          keeps the login it started with, and sends none from its next start.";

    VoiceCredentialSet = "voice.credential.set", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Keep the OpenAI key for voice calls on the owner's own account in this host's secret \
          store, replacing any key it holds. The host takes it on its local socket only, and \
          never answers with it.";

    VoiceCredentialRemove = "voice.credential.remove", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Delete the OpenAI key this host holds for voice calls on the owner's own account. \
          Removing a key the host does not hold is answered as removing one it does. The host \
          keeps the key, and says so, while a call on it is not confirmed closed.";

    VoiceCredentialForgetCalls = "voice.credential.forget_calls", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Forget this host's record of calls on the owner's own OpenAI key, and keep the key. \
          The owner runs it when a call has ended and the host could not confirm it, for example \
          after the key was revoked at the provider.";

    PrivacySet = "privacy.set", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Turn privacy mode on or off for this environment, at the host itself: a paired device \
          whose grant carries `host.manage` reads where it stands with `privacy.status`, and no \
          paired device can turn it on or off. The change is recorded, and the generation \
          advanced, before any subsystem is touched; the answer says where it stands.";

    PrivacyStatus = "privacy.status", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Where privacy mode stands: its generation, whether its last change has taken effect, \
          what each session still owes, what is kept and what had already left this host.";

    PrivacyRetainedDelete = "privacy.retained.delete", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("the reference of the copy"),
    doc: "Ask the service that holds a copy privacy mode listed as having left this host to \
          delete it, at the host itself: the copy is named by the reference `privacy.status` \
          shows for it, and the call is its own action, apart from turning privacy mode on. \
          Privacy mode does not stop it. A copy the host holds no way to ask the removal of is \
          refused. The answer says whether the service confirmed the deletion, and where privacy \
          mode stands; the call keeps no record of its action, and asked again for the same copy \
          it asks again.";

    AccountSignIn = "account.sign_in", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start this host's own sign-in to the managed account service: listen on the loopback \
          address the desktop client is registered with, and keep the grant that comes back from \
          the person's browser in this host's secret store. The address the person opens is read \
          with account.status. Nothing in the answer is a token.";

    AccountSignOut = "account.sign_out", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "End this host's own sign-in to the managed account service: remove the grant from this \
          host's secret store and ask the service to end it. Refused while a voice call is open, \
          because a call closes under the account it started under. The answer says whether an \
          account was signed in and whether the service acknowledged ending it; nothing in it is \
          a token.";

    AccountStatus = "account.status", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Where this host's sign-in to the managed account service stands: signed out, waiting for \
          the browser, signed in at which service, or ended, and how the last attempt ended.";

    AccountStorageSignIn = "account.storage_sign_in", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start this host's own sign-in to the storage service its owner runs, the one \
          `storage.origin` names: listen on the loopback address the desktop client is \
          registered with, and keep the grant that comes back from the person's browser in this \
          host's secret store, apart from the managed account's. The grant asks for backup \
          storage and nothing else. A host whose `storage.origin` names no service of its \
          own is refused. The address the person opens is read with account.storage_status. \
          Nothing in the answer is a token.";

    AccountStorageSignOut = "account.storage_sign_out", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "End this host's own sign-in to the storage service its owner runs: remove the grant \
          from this host's secret store and ask that service to end it. The managed account is \
          not touched. A host whose `storage.origin` names no service of its own is refused. The \
          answer says whether an account was signed in and whether the service acknowledged \
          ending it; nothing in it is a token.";

    AccountStorageStatus = "account.storage_status", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Where this host's sign-in to the storage service its owner runs stands: signed out, \
          waiting for the browser, signed in at which service, or ended, and how the last attempt \
          ended. A host whose `storage.origin` names no service of its own is refused.";

    BackupRead = "backup.read", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "One read of what the managed storage service holds, for a restore that runs in the \
          command line: which service this host is configured for and whether it may be asked, \
          the recovery bundle at a locator, the newest generation published for an archive held \
          to a checkpoint, or one range of a stored object. The host relays ciphertext and public \
          records with its own account and sees no seed, plaintext, file name or destination. It \
          answers none of the last three while privacy mode is on, and it sends nothing while the \
          service has asked to be left alone, answering what is left of the delay instead.";

    BackupStatus = "backup.status", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Where this host's backups stand, for the owner who is setting them up: which storage \
          service this host is configured for and whether it may be asked, whether backups are set \
          up, being set up or not, the host's writer and producer by public key and identifier, \
          and what the account holds at the service.";

    BackupCheckpoint = "backup.checkpoint", HostAndEnvironment,
    effect: Read, ingress: [PairedDevice], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The newest backup generation of the current setup that this host's storage service \
          accepted and the host still keeps, read from the host's own records without asking the \
          service: the archive, the service, the generation and the hash of its encrypted \
          manifest. Null when the host has no backup setup or no such generation. For an owner \
          device to keep.";

    BackupEnable = "backup.enable", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("archive identifier"),
    doc: "Set this host's backups up, at the host itself: write the sealed recovery bundle to the \
          storage service, enrol the host's writer for the archive, turn managed backup storage \
          on, and record the setup, in that order. The host is given the recovery recipient's \
          public key, the bundle's locator and the sealed bundle, and never the recovery seed. A \
          call whose answer was lost is made again with the same bytes and is answered from what \
          the first left.";

    BackupBundleWrite = "backup.bundle.write", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("request identity"),
    doc: "Move the recovery bundle on by one compare-and-swap at its locator, for a restore that \
          has verified a generation and records it. The call names the place the bundle was read \
          at and carries the sealed bundle; it replaces a bundle that is still there and makes \
          none. The host relays ciphertext with its own account and sees no seed or content. The \
          bundle is key material, so privacy mode does not stop the call. It sends nothing while \
          the service has asked to be left alone, and keeps no record of the write.";

    HostUpdateHandover = "host.update.handover", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Make way for another installed release: close this control daemon's gate to new \
          sessions, let the creates it started settle, say how it was started, and stop when \
          told to. No session stops.";

    HostStop = "host.stop", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("the daemon keeps no record of the request; asked again \
                                            it finds the stop under way and is taken the same"),
    doc: "Stops this control daemon. It is served on the daemon's local socket alone. It closes \
          the gate to new sessions, waits up to ten seconds for creates that are under way, \
          answers the daemon's process identifier, the count of creates that did not settle and \
          how the daemon was started, and then ends the daemon. No session stops. With \
          `launch_only` set it stops nothing, closes no gate and answers only how the daemon was \
          started. A request states `launch_only`. While the host owes a fence the answer is \
          withheld, and a stop still ends the daemon. It is served while the local owner's \
          membership lease has lapsed, and it keeps no record of the request.";

    HostSearchPathReport = "host.search_path.report", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("the daemon keeps no record of the request; a report \
                                            replaces the one before it whole"),
    doc: "Tell the daemon the search path of a `kr` command that the user ran, at the host \
          itself, so that it looks for agent programs where that command does. The request holds the \
          directories and nothing else: at most 256 of them and 16,384 bytes in all, an empty or \
          relative entry is dropped, and a report over either bound is refused whole. The daemon \
          keeps the report in its memory and in a file of its state directory, and replaces the \
          earlier one with it, so a restart keeps it.";

    HostAgentProgramsList = "host.agent_programs.list", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY,
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "For each agent package this host holds or its build carries, whether a program of the \
          package is found in the known search paths, and what stands of the package: installed, \
          enabled, admitted, the grant its command integration needs, the integration's state \
          and whether this build's compiled generation holds it, with the catalogue id, version \
          and package hash of this build's release of it, which `plugin.install` takes. The look never \
          runs a program, and the answer holds no path of any file or directory.";

    DescriptionSetup = "description.setup", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "What session descriptions offer on this host: the profile, its exact size and where the \
          fetch would reach before anything is fetched, how a fetch is going, the two settings, \
          and what state inference is in.";

    DescriptionConfigure = "description.configure", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Turn session descriptions on or off, or allow inference on battery, at the host \
          itself. The setting is recorded in the host's configuration and applies at once: \
          turning them off cancels the work in flight and ends the description process.";

    DescriptionDownload = "description.download", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start or cancel the fetch of the selected profile's files, at the host itself. A \
          fetch needs no account, checks every file against the profile before it keeps it, and \
          a cancellation deletes what it had written.";

    MachineJoin = "machine.join", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Move this environment into the machine group the owner names, against the group and \
          revision the owner saw. The environment records its own group, and no other \
          environment's changes with it.";

    MachineMerge = "machine.merge", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Take this environment's part in merging its machine group into another, against the \
          group and revision the owner saw. A merge of independent environments is one such step \
          on each of them.";

    MachineSplit = "machine.split", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Move this environment into a fresh machine group of its own, against the group and \
          revision the owner saw.";

    OrganisationEnrol = "organisation.enrol", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: ACTION,
    doc: "Opt this host into an organisation's policy and pin the chain of keys that signs it, on \
          an owner confirmation that names exactly that chain's root and the key signing now.";

    OrganisationList = "organisation.list", HostAndEnvironment,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The organisations this host is enrolled in, the key each is pinned to, the policy \
          applied for each with the adapters it allows, the adapters the policies allow together \
          and the adapters the catalogue admits under now, the devices bound to member accounts \
          and the lease each holds, whether exclusive management is on, and every time it was \
          turned off, with how the owner confirmed it.";

    OrganisationPolicyApply = "organisation.policy.apply", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("organisation id + policy revision"),
    doc: "Apply an organisation's signed policy to this host: the adapters it allows are the only \
          ones the host admits, with every other organisation's list intersected. The policy is \
          verified under the key the organisation's chain ends with, which the request can carry \
          when it has moved, and is refused at or below the revision the host holds unless it \
          is that policy again. That policy sent again changes nothing the host keeps and puts \
          its adapters in force again, so a request that could not is sent again and no answer \
          is kept for it. The owner confirmed the organisation's keys when enrolling, and a \
          policy never enlarges what the host allows without one, so it needs no new \
          confirmation.";

    OrganisationExclusiveSet = "organisation.exclusive.set", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: ACTION,
    doc: "Make this host exclusively organisation-managed, so a personal grant answers to a \
          membership lease like any other, or end that, on an owner confirmation. Turning it on \
          is refused while no enrolment or no owner device that can recover the host exists; \
          turning it off records how the owner confirmed it.";

    OrganisationWithdraw = "organisation.withdraw", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Leave an organisation's policy: every grant that requires it stops being honoured, and \
          the host fences the connections admitted under it. A restriction, so it needs no \
          owner confirmation.";

    HostPolicyConfirm = "host.policy.confirm", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("the wait a restored policy holds"),
    doc: "Confirm, at the host itself, the policy this host holds after it found that policy \
          restored from an earlier state, which ends the wait that refuses every grant but the \
          owner's at this machine. No owner device can confirm it, since the wait refuses every \
          owner device, and no ceremony stands in for the person at the machine. It confirms the \
          policy as it stands and changes none of it: what the restore revived is ended by the \
          commands that end it. The host keeps no record of the call, so asked again after a \
          reply was lost it answers that it lifted nothing.";

    MembershipPresent = "membership.present", HostAndEnvironment,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(ResourceOwner)],
    selectors: [Device],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("the lease's signing-input digest"),
    doc: "Present the membership lease the organisation signed for this device, with the \
          organisation's chain when it has moved, so the host answers for the device while the \
          lease lasts. The device acts on its own standing and proves its own key. At the host's \
          own socket the lease is the one signed for the host's own key, which the host's local \
          owner answers to while the host is exclusively organisation-managed.";

    // ----- Pairing --------------------------------------------------------------------------
    PairInvite = "pair.invite", Pairing,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, Invitation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: ACTION,
    doc: "Issue a five-minute single-use pairing invitation in code or direct mode.";

    PairRedeem = "pair.redeem", Pairing,
    effect: Write, ingress: [UnpairedPeer], rights: [basis(PairingTranscript)],
    selectors: [Invitation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: InvitationDeadline,
    confirmation: None, idempotency: keyed("invitation_id + attempt_id"),
    doc: "Redeem an invitation from the bounded pre-authorisation surface.";

    PairFinish = "pair.finish", Pairing,
    effect: Write, ingress: [UnpairedPeer], rights: [basis(PairingTranscript)],
    selectors: [Invitation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: InvitationDeadline,
    confirmation: None, idempotency: keyed("invitation_id + attempt_id"),
    doc: "Bind the pairing transcript to the live iroh endpoint identities.";

    PairConfirm = "pair.confirm", Pairing,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(IssuingOwnerContext)],
    selectors: [Invitation, Device, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: InvitationDeadline,
    confirmation: Always, idempotency: keyed("invitation_id + client bundle hash"),
    doc: "Commit the device record and its grant after owner approval.";

    PairCancel = "pair.cancel", Pairing,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(IssuingOwnerContext)],
    selectors: [Invitation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: InvitationDeadline,
    confirmation: None, idempotency: keyed("invitation_id"),
    doc: "Consume an invitation without issuing a grant.";

    PairStatus = "pair.status", Pairing,
    effect: Read, ingress: [UnpairedPeer, LocalIpc, PairedDevice],
    rights: [
        basis_when(PairingTranscript, CandidateEndpoint),
        basis_when(IssuingOwnerContext, IssuingOwner),
    ],
    selectors: [Invitation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: InvitationDeadline,
    confirmation: None, idempotency: READ,
    doc: "Report a pending or committed pairing result, never secret material.";

    // ----- Devices --------------------------------------------------------------------------
    DeviceList = "device.list", Devices,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)], selectors: [Device],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Paired devices, their key purposes, when each pairing ends, and how the authority feed \
          stands.";

    DeviceRevoke = "device.revoke", Devices,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Device, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Revoke a device. Completion requires the per-worker dispatch barrier, not a lease timer.";

    DevicePreviewKeyUpdate = "device.preview_key.update", Devices,
    effect: Write, ingress: [PairedDevice], rights: [basis(ResourceOwner)], selectors: [Device],
    history: NotApplicable, capability: cap("device.preview_key", DeviceKeyRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Rotate this device's own notification-preview key through its paired proof.";

    DevicePushRegister = "device.push.register", Devices,
    effect: Write, ingress: [PairedDevice], rights: [basis(ResourceOwner)], selectors: [Device],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Hand this host the delivery credential this device's installation was issued for it, \
          so the host can notify this device. The host asks the gateway whether it takes the \
          credential's bearer and holds the authorisation for the host's own key before it \
          keeps anything.";

    DeviceKeysComplete = "device.keys.complete", Devices,
    effect: Write, ingress: [PairedDevice], rights: [basis(ResourceOwner)], selectors: [Device],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Declare this device's own four public keys once, signed by the authorisation key its \
          pairing recorded, so the host keeps every key it binds.";


    // ----- Plugin catalogues ----------------------------------------------------------------
    CatalogueList = "catalogue.list", PluginCatalogues,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Catalogue],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Configured plugin catalogues, their roots, generations and budgets.";

    CatalogueAdd = "catalogue.add", PluginCatalogues,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Catalogue],
    history: NotApplicable, capability: cap("catalogue.root", RepositoryGeneration),
    freshness: ActionWindow, confirmation: Always, idempotency: ACTION,
    doc: "Trust a new catalogue root. A new root always requires fresh owner confirmation.";

    CatalogueSync = "catalogue.sync", PluginCatalogues,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Catalogue],
    history: NotApplicable, capability: cap("catalogue.root", RepositoryGeneration),
    freshness: ActionWindow, confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Synchronise a catalogue generation within its verified trust ceiling.";

    CataloguePin = "catalogue.pin", PluginCatalogues,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Catalogue],
    history: NotApplicable, capability: cap("catalogue.root", RepositoryGeneration),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Pin a catalogue to an exact generation.";

    CatalogueRemove = "catalogue.remove", PluginCatalogues,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Catalogue],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove a catalogue and stop trusting its root.";

    // ----- Plugins --------------------------------------------------------------------------
    PluginList = "plugin.list", Plugins,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Plugin, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Installed plugins, their pinned packages and their enabled state.";

    PluginInstall = "plugin.install", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Catalogue, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: ActionWindow, confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Install a verified package inside the repository's trust ceiling.";

    PluginSetup = "plugin.setup", Plugins,
    effect: Write, ingress: [PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Catalogue, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: ActionWindow, confirmation: Always, idempotency: ACTION,
    doc: "Set up a verified bundled plugin with the initiating owner's confirmation.";

    PluginRemove = "plugin.remove", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove an installed plugin from an environment.";

    PluginPin = "plugin.pin", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Pin a plugin to an exact package hash.";

    PluginEnable = "plugin.enable", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Enable an installed plugin in an environment.";

    PluginDisable = "plugin.disable", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Disable an installed plugin without removing it.";

    PluginGrant = "plugin.grant", Plugins,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Plugin, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: ActionWindow, confirmation: Always, idempotency: ACTION,
    doc: "Grant a plugin capability. Executable and native-bridge capabilities need confirmation.";

    PluginCapabilities = "plugin.capabilities", Plugins,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [], selectors: [Plugin, Environment],
    history: NotApplicable, capability: cap("plugin.package", PackageHash),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "What one installed plugin can currently do under its verified package.";

    // ----- Plugin actions -------------------------------------------------------------------
    PluginActionInvoke = "plugin.action.invoke", PluginActions,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(PluginEffectRights)],
    selectors: [Plugin, Session, ApplicationInstance, Draft],
    history: GrantLowerBound, capability: cap("plugin.action", PackageHash),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Invoke a registered plugin action. Its own entry adds the rights this call intersects.";

    // ----- Question source (private IPC only) -----------------------------------------------
    QuestionCreate = "question.create", QuestionSource,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)],
    selectors: [Session, Question],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Create a question from a verified originating application. Source ownership never \
          impersonates a human answer or chooses an ungranted destination.";

    QuestionReadOwn = "question.read_own", QuestionSource,
    effect: Read, ingress: [LocalIpc], rights: [basis(LocalCallerToken), basis(ResourceOwner)],
    selectors: [Session, Question],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the questions this source created.";

    QuestionCancelOwn = "question.cancel_own", QuestionSource,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken), basis(ResourceOwner)],
    selectors: [Session, Question],
    history: NotApplicable, capability: cap("question", QuestionRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Cancel a question this source created.";

    AlertCreate = "alert.create", QuestionSource,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Raise an alert from a verified originating application.";

    AgentSignalSet = "agent.signal.set", QuestionSource,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "An agent's hook says the agent works, waits or is done. A hint from a program of the \
          session, never proof of a prompt and never an approval; it carries no text of the \
          caller.";

    ItemCreate = "item.create", QuestionSource,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Offer one web address to the owner's phone, from a program of the session that its \
          `BROWSER` variable names. It raises a quiet item: no answer, no push and no reminder, \
          and it ends 30 minutes after it was raised or when a person dismisses it, whatever the \
          program does. The host keeps the address in memory alone, never on disk, in a log or in \
          a backup of its own, and an owner device that offered `question.items/1` reads it; \
          nobody else is told that an item exists. A program's own fallback may still print the \
          address into its terminal, and a terminal's output is retained and exported.";

    // ----- Question user interface ----------------------------------------------------------
    QuestionRead = "question.read", QuestionUserInterface,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session, Question],
    history: NamedCurrentResources, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read questions this actor may see, at their exact current revision.";

    QuestionAnswer = "question.answer", QuestionUserInterface,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(QuestionRespond)],
    selectors: [Session, Question],
    history: NamedCurrentResources, capability: cap("question", QuestionRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Answer the exact question revision shown, resolved atomically. Only a question the \
          caller's history reaches, or its grant names while it is open, can be answered. The \
          result shows the question under the caller's present view authority and history scope, \
          and the same holds for a retained copy of it.";

    QuestionCancel = "question.cancel", QuestionUserInterface,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(QuestionRespond)],
    selectors: [Session, Question],
    history: NamedCurrentResources, capability: cap("question", QuestionRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Cancel the exact question revision shown, resolved atomically. Only a question the \
          caller's history reaches, or its grant names while it is open, can be cancelled. The \
          result shows the question under the caller's present view authority and history scope, \
          and the same holds for a retained copy of it.";

    // ----- Skill setup ----------------------------------------------------------------------
    AgentToolsInstall = "agent_tools.install", SkillSetup,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, AgentTarget],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Install the contact skill for a target agent under an exact change manifest.";

    AgentToolsInstallUser = "agent_tools.install_user", SkillSetup,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, AgentTarget],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Install a user's agent tools. Only an explicit request can reverse a removal.";

    AgentToolsStatus = "agent_tools.status", SkillSetup,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, AgentTarget],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Report what is installed for a target agent, at which scope and version.";

    AgentToolsRemove = "agent_tools.remove", SkillSetup,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host, AgentTarget],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove the contact skill from a target agent under an exact change manifest.";

    // ----- Sessions -------------------------------------------------------------------------
    SessionList = "session.list", Sessions,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Environment],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List the sessions this actor may observe.";

    SessionCreate = "session.create", Sessions,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionCreate)],
    selectors: [Environment, Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Create a session. Deduplication happens in the controller before a worker exists.";

    SessionRead = "session.read", Sessions,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read one session's filtered metadata and current state.";

    SessionCommandResult = "session.command.result", Sessions,
    effect: Read, ingress: [LocalIpc], rights: [req(SessionView)], selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read how one command of a session ended, for a program at this machine that waits for \
          it: the command's serial, and for an ended one its status, duration, start and end. \
          The first question of a wait names no serial and binds the wait to the command that \
          runs, or to the next command to start; every later question names that serial. The \
          answer holds no command line, directory or output. A caller whose rights or history \
          do not reach the whole session, and any caller while privacy mode is on, is answered \
          `gone`. The worker serves this read to every process of this account as its local \
          owner, as it serves `session.read`: the limit of a wait to the environment of its \
          caller is the command's, not the worker's. A process bridge is a second way to ask, \
          and gives no more than `session.read` gives over the same bridge. The serials are the \
          commands kept plus the serials spent for waits bound at rest, so they are no exact \
          count: a caller with the right sees in a later answer that some wait was bound at rest \
          when privacy mode turned on or a command was left out, and a period spends at most one \
          serial. No answer carries a time or a count of the reports processed while privacy mode \
          was on. A report that arrives after the turn-off and is left out by the time boundary \
          can be counted, one at a time, by waits bound at rest between such reports. A question \
          that would bind a wait is refused as a resource unavailable while the worker serves \
          more than half of the connections it admits, the asking one among them. A question \
          that names a serial is answered at any count. A question that waits more than 250 ms \
          for the session or the attention fence is answered `busy`. A privacy turn-on of the \
          session waits up to five seconds after the last answer to a wait.";

    SessionProcesses = "session.processes", Sessions,
    effect: Read, ingress: [LocalIpc], rights: [req(SessionView)], selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the processes one session's worker had recorded, each checked against the \
          operating system now: the process and its start, its role in the session, whether it \
          is running, ended or unknown, and for a running one its parent as an identity and the \
          base name of its executable. The list is labelled recorded: it is what the worker \
          last wrote, not a live enumeration, and a process that started and ended between two \
          of the worker's observations is not in it. The answer is the local owner's and holds \
          no argument, environment, working directory or executable path.";

    SessionExternalStart = "session.external.start", Sessions,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start a program outside the session's job, for the local owner at this machine, outside \
          every session. The session's worker creates it in no job of its own, with the null \
          device for its standard streams and none of the worker's own `KR_` variables, and \
          records it as an external resource: closing the session does not end it, and the \
          closure lists it as a surviving resource of the kind `external` while it runs. The \
          answer names the process and its start. A worker that is not bound to the desktop, or \
          that runs where no job holds the session, refuses it as unsupported; a caller inside \
          the session is refused, whatever it says it is.";

    SessionOpen = "session.open", Sessions,
    effect: Read, ingress: [PairedDevice], rights: [basis(PresentViewAuthority)],
    selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Open a paired connection for one session under one grant, or for the host alone. The \
          connection then refuses a request for another session or under another grant, or, \
          opened for the host, serves the host's own reads and no worker; the answer carries the \
          rights the host decided the open with, or says the share has ended.";

    SessionGlance = "session.glance", Sessions,
    effect: Read, ingress: [PairedDevice], rights: [req(SessionView)],
    selectors: [Environment, Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read what each of up to 64 sessions is doing, for a paired device's list: working, \
          needs a person, done or none, and since when. The answer holds states and times and \
          no word of an agent, and it leaves out a session the caller may not read.";

    SessionClose = "session.close", Sessions,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionClose)],
    selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Close a session and hand its final metadata to the archive service.";

    SessionDescribe = "session.describe", Sessions,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "An authorised read of filtered session metadata, not arbitrary model control.";

    SessionRename = "session.rename", Sessions,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionRename)],
    selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Set a session's pinned label.";

    SessionScreenPreview = "session.screen.preview", Sessions,
    effect: Read, ingress: [LocalIpc], rights: [req(SessionView)],
    selectors: [Session],
    history: LiveViewOnly, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The text of the visible lines of the screen showing now, as a viewer holding a history \
          scope would first see it, for the issuer of a share to be shown before it exists. It \
          reaches neither the buffer that is not showing nor scrollback, and the host's own \
          owner is the only caller.";

    // ----- Attachments ----------------------------------------------------------------------
    SessionAttach = "session.attach", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionView), req_when(TerminalGeometry, GeometryClaim)],
    selectors: [Session, Attachment],
    history: LiveViewOnly, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Attach in semantic or terminal mode. A geometry claim needs terminal.geometry as well.";

    SessionDetach = "session.detach", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionView), basis(ResourceOwner)], selectors: [Session, Attachment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Detach this actor's own attachment and run geometry succession.";

    AttachmentConfigure = "attachment.configure", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [
        req(SessionView),
        basis(ResourceOwner),
        req_when(TerminalGeometry, GeometryClaim),
    ],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Withdraw or add an authorised geometry claim without displacing the current owner.";

    AttachmentViewport = "attachment.viewport", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionView), basis(ResourceOwner)], selectors: [Session, Attachment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Report this attachment's physical dimensions. It never changes the pseudoterminal.";

    TerminalResize = "terminal.resize", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalGeometry)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.geometry", GeometryEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Resize the pseudoterminal. Only the current geometry owner at the current epoch may.";

    TerminalGeometryTransfer = "terminal.geometry.transfer", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalGeometryTransfer)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.geometry", GeometryEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Hand geometry ownership to another eligible attachment.";

    TerminalPaletteSet = "terminal.palette.set", Attachments,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalPalette)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Set the session palette.";

    // ----- Input ----------------------------------------------------------------------------
    InputAcquire = "input.acquire", Input,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalInput)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.input", InputLeaseEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Acquire the input lease explicitly. There is no implicit remote acquisition.";

    InputRelease = "input.release", Input,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalInput)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.input", InputLeaseEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Release the input lease this actor holds.";

    InputInterrupt = "input.interrupt", Input,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalInput)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.input", InputLeaseEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Send an interrupt under the current lease.";

    InputWrite = "input.write", Input,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalInput)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("terminal.input", InputLeaseEpoch),
    freshness: InputLease, confirmation: None, idempotency: STREAM,
    doc: "Write ordered raw input under the current lease epoch and input sequence. Unsent or \
          ambiguously delivered keystrokes are discarded, never replayed.";

    InputPastePath = "input.paste_path", Input,
    effect: Write, ingress: [PairedDevice], rights: [req(TerminalInput), basis(ResourceOwner)],
    selectors: [Session, Attachment, Draft, Transfer],
    history: NotApplicable, capability: cap("terminal.input", InputLeaseEpoch),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Write the quoted path of a file bound to the caller's own draft into the session's \
          terminal as one paste, under the current input lease, with no Enter. The host reads \
          the path from the upload's own record after its checks, and the caller never learns \
          it. A paste that was not made leaves the file bound; one that was made takes it off \
          the draft. The answer is a closed word, and a repeat of the action writes the path \
          once.";

    InputPasteRead = "input.paste_read", Input,
    effect: Read, ingress: [PairedDevice], rights: [basis(ResourceOwner), basis(PresentViewAuthority)],
    selectors: [Session, Draft, Transfer, Action],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the owner's current bindings and any matching paste settlement.";

    // ----- Root integration (private IPC only) ----------------------------------------------
    RootEditorEnter = "root.editor.enter", RootIntegration,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "The validated root process reports that its line editor is active.";

    RootEditorLeave = "root.editor.leave", RootIntegration,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "The validated root process reports that its line editor is no longer active.";

    RootEditorFence = "root.editor.fence", RootIntegration,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Advance the root editor fence so an intervening local edit is detected.";

    RootEofDetach = "root.eof.detach", RootIntegration,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)],
    selectors: [Session, Attachment],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "The root shell reached end of file and the session detaches instead of exiting blindly.";

    RootCommandAccepted = "root.command.accepted", RootIntegration,
    effect: Write, ingress: [LocalIpc], rights: [basis(LocalCallerToken)], selectors: [Session],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "The root integration confirms that the installed command was accepted by the editor.";

    // ----- Shell launch ---------------------------------------------------------------------
    ShellLaunch = "shell.launch", ShellLaunch,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(TerminalInput)],
    selectors: [Session],
    history: NotApplicable, capability: cap("shell.root_integration", RootEditorFence),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Install and submit an argument vector or correctly quoted command through the trusted \
          root editor. An intervening local edit returns DRAFT_CONFLICT.";

    ShellLaunchSurface = "shell.launch.surface", ShellLaunch,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session],
    history: LiveViewOnly, capability: NO_CAPABILITY,
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "Whether the root editor is at an empty prompt a launch can be installed in, how the \
          asking connection stands to the session's input, the shell's name, and the agents the \
          host has a package for.";

    ShellLaunchCommandsList = "shell.launch.commands.list", ShellLaunch,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY,
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "The launch commands saved on this host, in the order they were first saved, and the \
          revision of the list. A paired device that may manage the host reads the exact command \
          lines, which can hold a secret.";

    ShellLaunchCommandsSave = "shell.launch.commands.save", ShellLaunch,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow, confirmation: None,
    idempotency: compare_and_swap("the revision of the saved launch commands the request was \
                                   decided from"),
    doc: "Save a launch command, or put it in place of the command with the same label. A request \
          decided against a revision the list has left writes nothing and is answered with the \
          list as it stands. The host refuses a command that breaks its rules. Only the local \
          caller saves.";

    ShellLaunchCommandsRemove = "shell.launch.commands.remove", ShellLaunch,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow, confirmation: None,
    idempotency: compare_and_swap("the revision of the saved launch commands the request was \
                                   decided from"),
    doc: "Remove the launch command with a label. A request decided against a revision the list \
          has left writes nothing and is answered with the list as it stands. Only the local \
          caller removes.";

    // ----- Agent state ----------------------------------------------------------------------
    AgentCapabilities = "agent.capabilities", AgentState,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, ApplicationInstance],
    history: GrantLowerBound, capability: cap("agent.binding", AgentBinding),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "What the bound agent can currently do, with its capability evidence.";

    AgentSnapshot = "agent.snapshot", AgentState,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, ApplicationInstance],
    history: GrantLowerBound, capability: cap("agent.binding", AgentBinding),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "A filtered snapshot of the bound agent's shared state.";

    AgentCommands = "agent.commands", AgentState,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, ApplicationInstance],
    history: GrantLowerBound, capability: cap("agent.binding", AgentBinding),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "The commands the bound agent advertises.";

    AgentTerminalCommands = "agent.terminal_commands", AgentState,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, ApplicationInstance],
    history: GrantLowerBound, capability: cap("agent.binding", AgentBinding),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "The commands the bound agent's package declares for the agent's own terminal, only \
          where the agent's installed build is one the package is qualified for, with the state \
          that says which of three holds. It describes commands and writes nothing to a \
          terminal.";

    // Section 11 asks for the publisher and the original request of an interpreted approval to be
    // open to inspection. The answer is the retained record of what the decoder read and offered,
    // so it meets the history filter as a named current resource does. A paired device's read
    // carries its grant's history scope to the session's worker, which holds the record to it.
    AgentApprovalInspect = "agent.approval.inspect", AgentState,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session, ApplicationInstance],
    history: NamedCurrentResources, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "What an installed decoder read of one approval request and the decisions it offered, \
          with the request's original bytes and where it stands now. It records what the decoder \
          said, not that the decoder read the request correctly.";

    // ----- Agent mutations ------------------------------------------------------------------
    AgentPromptSubmit = "agent.prompt.submit", AgentMutations,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(AgentPrompt)],
    selectors: [Session, ApplicationInstance, Draft],
    history: NotApplicable, capability: cap("agent.prompt", AgentBinding),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Submit a prompt. Applied means upstream admission, not task completion.";

    AgentPromptQueue = "agent.prompt.queue", AgentMutations,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(AgentPrompt)],
    selectors: [Session, ApplicationInstance, Draft],
    history: NotApplicable, capability: cap("agent.prompt", AgentBinding),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Queue a prompt behind the current turn.";

    AgentTurnSteer = "agent.turn.steer", AgentMutations,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(AgentPrompt)],
    selectors: [Session, ApplicationInstance],
    history: NotApplicable, capability: cap("agent.steer", AgentBinding),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Steer the current turn where the upstream agent supports it.";

    AgentTurnCancel = "agent.turn.cancel", AgentMutations,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(AgentCancel)],
    selectors: [Session, ApplicationInstance],
    history: NotApplicable, capability: cap("agent.cancel", AgentBinding),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Cancel the current turn using its typed request and current turn identifier.";

    AgentApprovalRespond = "agent.approval.respond", AgentMutations,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AgentApprovalRespond)],
    selectors: [Session, ApplicationInstance],
    history: NotApplicable, capability: cap("agent.approval", AgentBinding),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Answer an upstream approval request at its exact revision and pending state.";

    // ----- Drafts and media -----------------------------------------------------------------
    DraftCreate = "draft.create", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(ResourceOwner)],
    selectors: [Environment, Draft],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Create a device-owned draft that survives attachment replacement.";

    DraftRead = "draft.read", DraftsAndMedia,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [basis(ResourceOwner)],
    selectors: [Draft],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the target, state, revision and ordered file metadata of the caller's draft.";

    DraftUpdate = "draft.update", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(ResourceOwner)],
    selectors: [Draft],
    history: NotApplicable, capability: cap("draft", DraftRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Update a draft at its exact revision. A draft is never submitted automatically.";

    DraftDiscard = "draft.discard", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(ResourceOwner)],
    selectors: [Draft],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "End a draft of the caller's own and release the places it holds. A draft a prompt named, or one an attachment of which the agent was offered, is refused and kept as the record of what the agent was sent. Uploads the draft bound are not changed.";

    AgentDraftAddAttachment = "agent.draft.add_attachment", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [basis(ResourceOwner), req(FilesUpload), req(AgentPrompt)],
    selectors: [Draft, Transfer, Session, ApplicationInstance],
    history: NotApplicable, capability: NO_CAPABILITY,
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Bind a completed attachment handle to a draft. A manual terminal workflow needs no declaration; any other insertion path needs one from the session's integration.";

    UploadBegin = "upload.begin", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesUpload)],
    selectors: [Environment, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Reserve the declared size and return an upload identifier, chunk size and expiry.";

    UploadStatus = "upload.status", DraftsAndMedia,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesUpload)],
    selectors: [Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Report verified chunk status so an interrupted transfer resumes without republishing.";

    UploadChunk = "upload.chunk", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesUpload)],
    selectors: [Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("upload_id + chunk index + chunk digest"),
    doc: "Send one chunk with its index, exact length and digest. A matching duplicate is \
          acknowledged; a conflicting duplicate invalidates the upload.";

    UploadFinish = "upload.finish", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesUpload)],
    selectors: [Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("upload_id"),
    doc: "Verify the declared digest and size, then publish the attachment handle atomically.";

    UploadCancel = "upload.cancel", DraftsAndMedia,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow],
    rights: [req(FilesUpload), basis(ResourceOwner)], selectors: [Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("upload_id"),
    doc: "Cancel an unfinished upload and release its reservation.";

    DownloadBegin = "download.begin", DraftsAndMedia,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesRead)],
    selectors: [Environment, Transfer],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: keyed("transfer_id"),
    doc: "Open an immutable source revision or bounded staging snapshot and describe its chunks.";

    DownloadChunk = "download.chunk", DraftsAndMedia,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesRead)],
    selectors: [Transfer],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read one chunk of the same snapshot. Read authority is checked on every request.";

    TransferStreams = "transfer.streams", DraftsAndMedia,
    effect: Read, ingress: [PairedDevice], rights: [], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The stream kinds this host takes from a paired device. A device asks it before it begins an upload, because a host that takes no attachment-chunk stream could never receive the upload's chunks.";

    OfferBegin = "offer.begin", DraftsAndMedia,
    effect: Read, ingress: [PairedDevice],
    rights: [req(SessionView), req(FilesRead), req(HostManage)],
    selectors: [Environment, Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: keyed("offer_id"),
    doc: "Stage the copy of one file a program in the session offered the owner's phone, and describe its chunks. The owner's phone alone may ask, and only while the offer is open and privacy mode is off.";

    OfferAcknowledge = "offer.acknowledge", DraftsAndMedia,
    effect: Write, ingress: [PairedDevice],
    rights: [req(SessionView), req(FilesRead), req(HostManage), basis(ResourceOwner)],
    selectors: [Environment, Session, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("transfer_id"),
    doc: "Say the phone has the whole file: release the caller's own copy and end the offer as answered. A repeat answers as the first did.";

    SessionImages = "session.images", DraftsAndMedia,
    effect: Read, ingress: [PairedDevice], rights: [req(SessionView), req(FilesRead)],
    selectors: [Environment, Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List the images a session's prompts carried, newest first, one page at a time. An image is an attachment that a recorded prompt carried to the session, with its host-made thumbnail and the moment of the first prompt marker the host stored for it. Each page is decided again for the named session under the acting grant, whose history bound withholds an image from before it; the originals are not served.";

    // ----- Project repositories -------------------------------------------------------------
    ProjectList = "project.list", ProjectRepositories,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Environment, Project],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List environment-local repositories as scoped metadata.";

    ProjectRead = "project.read", ProjectRepositories,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [], selectors: [Project],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read one repository's scoped metadata.";

    ProjectInit = "project.init", ProjectRepositories,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(ProjectCreate)],
    selectors: [Environment, Project],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Initialise a repository at an authorised destination handle.";

    ProjectClone = "project.clone", ProjectRepositories,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(ProjectCreate)],
    selectors: [Environment, Project],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Clone into an authorised destination through the approved credential broker.";

    ProjectAdopt = "project.adopt", ProjectRepositories,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(ProjectCreate)],
    selectors: [Environment, Project],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Adopt an existing checkout through the explicit adoption flow.";

    ProjectLocationList = "project.location.list", ProjectRepositories,
    effect: Read, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Host, Environment, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List the directories the owner authorised for repository work.";

    ProjectLocationAuthorise = "project.location.authorise", ProjectRepositories,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Host, Environment, Grant, ProjectLocation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Authorise one opened directory for one grant and purpose.";

    ProjectLocationWithdraw = "project.location.withdraw", ProjectRepositories,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [ProjectLocation, Host, Environment, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Withdraw one authorised location, finally.";

    ProjectLocationAttach = "project.location.attach", ProjectRepositories,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Project, ProjectLocation, Host, Environment, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Bind one repository to the source location it is read through.";

    ProjectOperationCancel = "project.operation.cancel", ProjectRepositories,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [basis(ResourceOwner)],
    selectors: [Project, Action],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Cancel owned repository work and report retained or removed staging paths.";

    // ----- Workspaces -----------------------------------------------------------------------
    WorkspaceList = "workspace.list", Workspaces,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Environment, Workspace],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List workspaces. A view never implies deletion.";

    WorkspaceCreate = "workspace.create", Workspaces,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(WorkspaceManage)],
    selectors: [Project, Workspace],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Create a shared or isolated workspace with explicit inclusion rules.";

    WorkspaceRead = "workspace.read", Workspaces,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [], selectors: [Workspace],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read one workspace's policy and bound sessions.";

    WorkspaceRemove = "workspace.remove", Workspaces,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(WorkspaceManage)],
    selectors: [Workspace],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove a workspace once its retention rules and pins permit it.";

    // ----- Changes and diffs ----------------------------------------------------------------
    DiffRead = "diff.read", ChangesAndDiffs,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesRead)],
    selectors: [Workspace, ChangeSet],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read a diff with repository identity, base, head and content revisions.";

    DiffApply = "diff.apply", ChangesAndDiffs,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesApplyDiff)],
    selectors: [Workspace, ChangeSet],
    history: NotApplicable, capability: cap("workspace.destination", ChangeSetVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Apply a diff under the destination's concurrency contract. A preflight conflict returns \
          DRAFT_CONFLICT without any write.";

    DiffRevert = "diff.revert", ChangesAndDiffs,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesApplyDiff)],
    selectors: [Workspace, ChangeSet],
    history: NotApplicable, capability: cap("workspace.destination", ChangeSetVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Revert a previously applied change under the same destination contract.";

    ChangesetCapture = "changeset.capture", ChangesAndDiffs,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(ChangesetCreate)],
    selectors: [Workspace, ChangeSet],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Capture an immutable change-set version with its policy and provenance.";

    ChangesetRead = "changeset.read", ChangesAndDiffs,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(FilesRead)],
    selectors: [ChangeSet],
    history: GrantLowerBound, capability: cap("changeset", ChangeSetVersion),
    freshness: CurrentAuthority, confirmation: None, idempotency: READ,
    doc: "Read one exact change-set version.";

    ChangesetTestReports = "changeset.test_reports", ChangesAndDiffs,
    effect: Read, ingress: [LocalIpc], rights: [req(FilesRead)], selectors: [ChangeSet],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read what this host made of the test reports the suites that ran against one exact \
          change-set version wrote: for each declared output in a documented format, the format, \
          the counts taken from the cases, and the cases that did not pass plainly, by name. A \
          reading is labelled parsed; a document that opened as a documented format and could not \
          be read says why. The answer is the local owner's and holds no failure text.";

    ChangesetMaterialize = "changeset.materialize", ChangesAndDiffs,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(WorkspaceManage)],
    selectors: [ChangeSet, Workspace],
    history: NotApplicable, capability: cap("changeset", ChangeSetVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Materialise an exact change-set version into an independent workspace.";

    // ----- Review and attention -------------------------------------------------------------
    ReviewRead = "review.read", ReviewAndAttention,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session, ChangeSet],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read review state bound to exact change-set versions.";

    ReviewAcknowledge = "review.acknowledge", ReviewAndAttention,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session, ChangeSet],
    history: NotApplicable, capability: cap("review", ReviewSubjectVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Acknowledge review of one version. It affects only this actor and mutates no code.";

    AttentionRead = "attention.read", ReviewAndAttention,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [basis(PresentViewAuthority)],
    selectors: [Environment, Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the attention inbox for this actor's scope.";

    AttentionAcknowledge = "attention.acknowledge", ReviewAndAttention,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(PresentViewAuthority)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Acknowledge an attention item for this actor only.";

    AttentionQuietHours = "attention.quiet_hours", ReviewAndAttention,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Environment],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Set or clear the quiet-hours window. It defers audible delivery and drops nothing.";

    VisitAcknowledge = "visit.acknowledge", ReviewAndAttention,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Record this actor's visit so changed-since-last-visit stays per actor.";

    VisitChanged = "visit.changed", ReviewAndAttention,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "What changed since this actor's last visit, with omitted history stated as a gap.";

    // ----- Pending action control -----------------------------------------------------------
    ActionCancel = "action.cancel", PendingActionControl,
    effect: Write, ingress: [LocalIpc, PairedDevice, Workflow],
    rights: [
        basis_when(ResourceOwner, OwnSubject),
        req_when(HostManage, OtherActor),
    ],
    selectors: [Action],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Cancel an undispatched intent atomically. After a dispatch marker, cancellation is a \
          separate upstream action with its own receipt.";

    // ----- Owner confirmation ---------------------------------------------------------------
    OwnerConfirmationRequest = "owner.confirmation.request", OwnerConfirmation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(IssuingOwnerContext)],
    selectors: [Host, Action],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start a confirmation ceremony bound to one single-use action digest.";

    OwnerConfirmationPending = "owner.confirmation.pending", OwnerConfirmation,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Host, Action],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The confirmation challenges an owner can still answer, each with the exact action it \
          approves, so a separately paired owner device can approve what the local owner asked.";

    OwnerConfirmationComplete = "owner.confirmation.complete", OwnerConfirmation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [basis(IssuingOwnerContext)],
    selectors: [Host, Action],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: keyed("single-use action digest"),
    doc: "Complete the ceremony with a protected user-verification context. A click that desktop \
          automation can synthesise is not that proof.";

    HostClockEstablish = "host.clock.establish", OwnerConfirmation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: ACTION,
    doc: "Trust this host's wall clock again, on an owner confirmation that names exactly that: \
          it ends the host-wide distrust of the clock, the holds that follow from it and a lost \
          clock continuity, in one step, and never revives an object that already expired.";

    OwnerSignerEnrol = "owner.signer.enrol", OwnerConfirmation,
    effect: Write, ingress: [LocalIpc], rights: [req(HostManage)],
    selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: Always, idempotency: ACTION,
    doc: "Enrol a security key as a presence signer, on an owner confirmation that names exactly \
          that key and on the key's own signature that it was present. Only the person at this \
          machine asks for it.";

    OwnerSignerList = "owner.signer.list", OwnerConfirmation,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "The presence signers that stand, each with its key, its application and its name.";

    OwnerSignerRemove = "owner.signer.remove", OwnerConfirmation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(HostManage)],
    selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Remove a presence signer. It only restricts: the signer's old answers never stand \
          again, and the same key enrolled again is a new signer.";

    // ----- State recovery -------------------------------------------------------------------
    EventsSubscribe = "events.subscribe", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, EventStream],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Subscribe to an event stream from a cursor.";

    EventsSnapshot = "events.snapshot", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, EventStream],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Take a filtered snapshot and the cursor it was taken at, after RESYNC_REQUIRED.";

    AgentInstances = "agent.instances", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read a session's live agent instances and the requests of theirs that wait on a \
          person, without the screen, the geometry, the input lease or the attachments.";

    AgentConversation = "agent.conversation", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Whether a session has a conversation that its host serves: a state, absent or \
          served, and no text. It answers before any capability exists and stays served after \
          the agent has ended.";

    HistoryPage = "history.page", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow], rights: [req(SessionView)],
    selectors: [Session, EventStream],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Page retained history. A history request never creates a worker.";

    HistoryTimes = "history.times", StateRecovery,
    effect: Read, ingress: [LocalIpc], rights: [req(SessionView)],
    selectors: [Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read when a closed session's retained output was produced: the intervals of its cursors \
          and the wall-clock reading at which each began, and whether the host could prove its \
          clock then. Output in no interval has no recorded time. A history request never \
          creates a worker.";

    ActionRead = "action.read", StateRecovery,
    effect: Read, ingress: [LocalIpc, PairedDevice, Workflow],
    rights: [basis(ResourceOwner), basis(PresentViewAuthority)],
    selectors: [Action, Environment, Session],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read a retained receipt. Owning the identifier is not enough: present view authority \
          over the subject the receipt names is checked before it is returned, so a device that \
          lost its scope cannot retrieve protected information through an old action identifier. \
          A receipt for a host effect resolves against that host scope, not against a session.";

    // ----- Sharing --------------------------------------------------------------------------
    GrantCreate = "grant.create", Sharing,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionShare), basis(IssuerDelegation)],
    selectors: [Session, Grant, Device],
    history: NotApplicable, capability: cap("grant.parent", AuthorityRevision),
    freshness: ActionWindow, confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Delegate a narrower grant. Persistent enlargement requires owner confirmation.";

    GrantRevoke = "grant.revoke", Sharing,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionShare), basis(IssuerDelegation)],
    selectors: [Grant],
    history: NotApplicable, capability: cap("grant.parent", AuthorityRevision),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Revoke a grant and its descendants. Completion uses the per-worker dispatch barrier.";

    GrantList = "grant.list", Sharing,
    effect: Read, ingress: [LocalIpc, PairedDevice],
    rights: [req(SessionShare), basis(IssuerDelegation)],
    selectors: [Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List grants this issuer may see, with their revisions and expiry.";

    GrantRedeem = "grant.redeem", Sharing,
    effect: Write, ingress: [PairedDevice], rights: [basis(InvitedDevice)],
    selectors: [SessionInvitation, Grant],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Redeem a session invitation, once, and activate the grant it carries. Only the device \
          the invitation names redeems it, and a withdrawn, expired or already redeemed \
          invitation activates nothing. The answer is the grant and carries no session text.";

    GrantHeld = "grant.held", Sharing,
    effect: Read, ingress: [PairedDevice], rights: [basis(ResourceOwner)], selectors: [Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "List what is offered to this device and what it holds, a page at a time: the \
          invitations that name it and the active shares of sessions still open. The device \
          asking is the one the connection authenticated as, and the answer carries none of \
          the text the issuer was shown.";

    GrantTransfer = "grant.transfer", Sharing,
    effect: Write, ingress: [LocalIpc], rights: [req(SessionShare), basis(IssuerDelegation)],
    selectors: [Session, Grant, Device],
    history: NotApplicable, capability: cap("grant.parent", AuthorityRevision),
    freshness: ActionWindow, confirmation: Always, idempotency: ACTION,
    doc: "Hand a session's control to another paired device: the receiving device is given an \
          active grant over the session and the transferring device's grant is revoked with \
          its descendants, in one commit. The person at this machine asks for it, and it spends \
          the owner confirmation an owner device recorded for exactly this transfer, once.";

    // ----- Services -------------------------------------------------------------------------
    PushInstallationRegister = "push.installation.register", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Installation],
    history: NotApplicable, capability: cap("push.installation", InstallationKeyRevision),
    freshness: ServiceCredential, confirmation: None,
    idempotency: keyed("token hash + installation key"),
    doc: "Bind a push token to an installation identity after the token-receipt challenge.";

    PushSenderIssue = "push.sender.issue", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Installation, Host],
    history: NotApplicable, capability: cap("push.installation", InstallationKeyRevision),
    freshness: ServiceCredential, confirmation: None, idempotency: keyed("sender record id"),
    doc: "Issue a host-scoped delivery credential for one installation.";

    PushSenderRenew = "push.sender.renew", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Installation, Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("sender record id"),
    doc: "Renew a delivery credential without changing destination, host key or rate policy.";

    PushSenderRevoke = "push.sender.revoke", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Installation, Host],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("sender record id"),
    doc: "Revoke a sender authorisation. A revoked record cannot renew.";

    MailboxRead = "mailbox.read", Services,
    effect: Read, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Mailbox],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: READ,
    doc: "Read encrypted mailbox envelopes. The service never sees their plaintext.";

    MailboxDeliver = "mailbox.deliver", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Mailbox],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("envelope id"),
    doc: "Place one sealed envelope in a recipient's mailbox. The service stores the routing \
          record and the ciphertext and never a plaintext field.";

    MailboxAcknowledge = "mailbox.acknowledge", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Mailbox],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("acknowledged sequence"),
    doc: "Acknowledge mailbox items the recipient has stored durably, so the service may remove \
          them. The replay identifiers outlive the items.";

    AuthoritySync = "authority.sync", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Host, Grant],
    history: NotApplicable, capability: cap("authority.feed", AuthorityRevision),
    freshness: ServiceCredential, confirmation: None,
    idempotency: keyed("authority revision + host acknowledgement"),
    doc: "Exchange signed revocation requests and host acknowledgements. Only the host issues its \
          own ordered revisions, and it rejects an older revision.";

    SyncCompareExchange = "sync.compare_exchange", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Mailbox],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("collection generation"),
    doc: "Publish encrypted settings, draft state or the recovery bundle under a \
          compare-and-exchange generation.";

    BackupManifest = "backup.manifest", Services,
    effect: Write, ingress: [ServiceClient], rights: [basis(ServiceCredential)],
    selectors: [Mailbox],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("backup generation"),
    doc: "Publish or fetch a backup generation manifest. Writer authority is verified.";

    StorageStatus = "storage.status", Services,
    effect: Read, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: READ,
    doc: "Report what managed storage this account holds, what is awaiting deletion and the \
          retention recorded for it.";

    StorageRetentionSet = "storage.retention.set", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: compare_and_swap("retention revision"),
    doc: "Turn managed backup storage on or off and record the number of daily snapshots the \
          account's backups keep, within the bounds the service publishes. It is off until this \
          is asked for. A change decided against a revision the record has left changes nothing \
          and is answered with the retention as it stands.";

    StorageUploadCreate = "storage.upload.create", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, StoredObject, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("installation id + request nonce"),
    doc: "Reserve the declared maximum and allocate one random object key, upload identifier and \
          immutable part table. No content is accepted before all of that exists.";

    StorageUploadPart = "storage.upload.part", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("upload id + part number"),
    doc: "Upload one part. The service reads at most the declared length plus one byte and \
          refuses an oversized or wrong-hash body before it writes the part's content.";

    StorageUploadComplete = "storage.upload.complete", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("upload id"),
    doc: "Complete the upload. The service verifies every part size and the total, settles the \
          hold as stored bytes, and answers a repeat with the result it already gave.";

    StorageUploadAbort = "storage.upload.abort", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, Transfer],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("upload id"),
    doc: "Abandon the upload. New parts and completions are fenced first, then the content stored \
          for the upload is removed, and the hold is given back only once that removal is \
          confirmed. The upload's record stays.";

    StorageObjectRead = "storage.object.read", Services,
    effect: Read, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, StoredObject],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: READ,
    doc: "Read a bounded range of one stored object's ciphertext. The service holds no key for it.";

    StorageObjectDelete = "storage.object.delete", Services,
    effect: Write, ingress: [ServiceClient],
    rights: [basis(ServiceCredential), basis(AccountToken)],
    selectors: [Installation, StoredObject],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ServiceCredential,
    confirmation: None, idempotency: keyed("installation id + request nonce"),
    doc: "Delete one stored object. It becomes a tombstone for the published window before the \
          ciphertext is removed and the allowance released.";

    // ----- Voice ----------------------------------------------------------------------------
    VoicePrepare = "voice.prepare", Voice,
    effect: Read, ingress: [PairedDevice], rights: [basis(VoiceGrant), req(VoiceUse)],
    selectors: [Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read what a voice session started now would reach, what would be sent with it and who \
          would be able to read that. It creates nothing: no provider session, no reservation, no \
          grant, and no context leaves the host for it.";

    VoiceStart = "voice.start", Voice,
    effect: Write, ingress: [PairedDevice], rights: [basis(VoiceGrant), req(VoiceUse)],
    selectors: [Session, VoiceSession],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Start a voice session. Budget and account checks happen at the managed broker.";

    VoiceStop = "voice.stop", Voice,
    effect: Write, ingress: [PairedDevice], rights: [basis(VoiceGrant), req(VoiceUse)],
    selectors: [VoiceSession],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Stop a voice session. Ending it revokes its voice grant immediately.";

    VoiceGrant = "voice.grant", Voice,
    effect: Write, ingress: [LocalIpc, PairedDevice],
    rights: [
        basis_when(ResourceOwner, OwnSubject),
        req_when(HostManage, OtherActor),
    ],
    selectors: [Host, Device, Session],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Create or change a voice grant, stating exactly which actions it permits. A device may \
          broaden its own; changing another device's needs host-management authority.";

    VoiceDelegate = "voice.delegate", Voice,
    effect: Write, ingress: [PairedDevice], rights: [basis(VoiceGrant), req(VoiceUse)],
    selectors: [Session, VoiceSession],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Submit a delegation from the paired device: its identifier and offset, and the fragments \
          of what the person said, which the host reads itself. A provider delegation identifier \
          is correlation data, never authority.";

    VoiceContext = "voice.context", Voice,
    effect: Read, ingress: [PairedDevice],
    rights: [basis(VoiceGrant), req(VoiceUse), req(SessionView)],
    selectors: [Session, VoiceSession],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read the selected voice context. Selection intersects this device's scope and never \
          uses the host owner's broader history.";

    VoiceControl = "voice.control", Voice,
    effect: Write, ingress: [PairedDevice], rights: [basis(VoiceGrant), req(VoiceUse)],
    selectors: [VoiceSession],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Control a call that runs on the host's own provider key: a heartbeat that says the phone \
          is still there, a mute, a fixed sentence for the model, or the question whether the host \
          heard a delegation. Only the host writes words to the model.";

    VoiceContextSend = "voice.context.send", Voice,
    effect: Write, ingress: [PairedDevice],
    rights: [basis(VoiceGrant), req(VoiceUse), req(SessionView)],
    selectors: [Session, VoiceSession],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: ACTION,
    doc: "Have the host write the selected voice context to a call on the host's own provider key. \
          Selection is the one `voice.context` makes; the host sends it in paced appends and \
          reports progress with the call's news.";

    // ----- Automation -----------------------------------------------------------------------
    WorkflowInstall = "workflow.install", Automation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Environment, Workflow],
    history: NotApplicable, capability: cap("workflow", WorkflowDefinitionVersion),
    freshness: ActionWindow, confirmation: WhenEnlargingAuthority, idempotency: ACTION,
    doc: "Install a versioned automation definition under an explicit workflow grant.";

    WorkflowEnable = "workflow.enable", Automation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Workflow],
    history: NotApplicable, capability: cap("workflow", WorkflowDefinitionVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Enable an installed definition at an exact revision.";

    WorkflowPause = "workflow.pause", Automation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Workflow],
    history: NotApplicable, capability: cap("workflow", WorkflowDefinitionVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Pause a definition. Exceeding a concurrency or budget limit pauses it automatically.";

    WorkflowRun = "workflow.run", Automation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Workflow],
    history: NotApplicable, capability: cap("workflow", WorkflowDefinitionVersion),
    freshness: ActionWindow, confirmation: None, idempotency: ACTION,
    doc: "Start a run, recording the trigger event, definition version and causal parent.";

    WorkflowRearm = "workflow.rearm", Automation,
    effect: Write, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Workflow],
    history: NotApplicable, capability: NO_CAPABILITY, freshness: ActionWindow,
    confirmation: None, idempotency: keyed("causal root + the budget generation it leaves"),
    doc: "Give a causal chain whose budget ran out a new one, under a grant this host holds with \
          the right to manage automation, and continue the chain from the descendants the \
          exhausted budget refused. A chain whose budget has not run out is refused. The re-arm \
          also resumes the runs that a ceiling of the chain paused at a node, moves the runs that \
          wait or run onto the new budget, and ends the attention item the chain raised. The \
          request names the generation it leaves, so a repeat of it after a lost reply is \
          answered with the generation the chain went to while the chain is still on it, and no \
          repeat gives a second budget. Nothing an event carries can rearm a chain.";

    WorkflowRead = "workflow.read", Automation,
    effect: Read, ingress: [LocalIpc, PairedDevice], rights: [req(AutomationManage)],
    selectors: [Workflow],
    history: GrantLowerBound, capability: NO_CAPABILITY, freshness: CurrentAuthority,
    confirmation: None, idempotency: READ,
    doc: "Read definitions, runs, node receipts and remaining causal budget.";
}

/// How a host that is exclusively organisation-managed treats a local caller's use of a method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalHold {
    /// Served whatever the local owner's membership lease says: the session's own tooling, what
    /// recovers the host, and what only ends access.
    Free,
    /// Served while the local owner's membership lease is live, and refused after it.
    Held,
}

/// The methods a local caller reaches on an exclusively organisation-managed host whatever its
/// membership lease says, apart from the session's own tooling ([`local_hold`]).
///
/// What recovers the host: presenting a lease, reading what the host holds, asking for, answering
/// and spending the owner's confirmations, establishing the clock, confirming a policy the host
/// found restored, and stopping the control daemon so that it can be started again. What only
/// restricts or ends
/// access: revoking a device or a grant, leaving an organisation, closing a session, detaching,
/// releasing input, and cancelling what is pending. And the reads those take their arguments from.
/// Every other method is held.
pub const LOCAL_RECOVERY: &[Method] = &[
    Method::MembershipPresent,
    Method::OrganisationList,
    Method::OrganisationExclusiveSet,
    Method::OwnerConfirmationRequest,
    Method::OwnerConfirmationPending,
    Method::OwnerConfirmationComplete,
    Method::HostClockEstablish,
    Method::DeviceRevoke,
    Method::GrantRevoke,
    Method::OrganisationWithdraw,
    Method::HostPolicyConfirm,
    Method::HostStop,
    Method::SessionClose,
    Method::SessionDetach,
    Method::InputRelease,
    Method::PairCancel,
    Method::ActionCancel,
    Method::HostInfo,
    Method::DeviceList,
    Method::GrantList,
    Method::SessionList,
];

/// Whether a local caller's use of `method` is held to the local owner's membership lease on an
/// exclusively organisation-managed host.
///
/// A pure function of the method, read from the authority table and not listed by hand: a method
/// whose entry always requires the local caller token is the session's own tooling (its hooks and
/// the terminal guard's probe) and is free, and so is a member of [`LOCAL_RECOVERY`]. Everything
/// else, including a method added later, is held. The token basis must be present in the entry;
/// an entry that requires nothing is not made free by a test that all of nothing holds.
#[must_use]
pub fn local_hold(method: Method) -> LocalHold {
    if LOCAL_RECOVERY.contains(&method)
        || method.entry().required_rights.iter().any(|required| {
            required.authority == RequiredAuthority::LocalCallerToken
                && required.when == RightCondition::Always
        })
    {
        LocalHold::Free
    } else {
        LocalHold::Held
    }
}

impl Method {
    /// Returns this method's authority entry.
    #[must_use]
    pub fn entry(self) -> &'static MethodEntry {
        let entry = &REGISTRY[self as usize];
        debug_assert!(
            entry.method == self,
            "registry order must match declaration order"
        );
        entry
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Returns the authority entry for a method name, or `None` when it is not listed.
#[must_use]
pub fn lookup(name: &str) -> Option<&'static MethodEntry> {
    Method::from_wire(name).map(Method::entry)
}

/// Decides whether a request may proceed past the registry.
///
/// Anything unlisted is denied. A listed method at an unsupported version is a schema failure. An
/// ingress class the entry does not list is denied whatever rights the caller holds.
#[must_use]
pub fn decide(name: &str, version: MethodVersion, ingress: ActorIngress) -> AuthorityDecision {
    let Some(entry) = lookup(name) else {
        return AuthorityDecision::Denied(DenialReason::UnlistedMethod);
    };
    if entry.version != version {
        return AuthorityDecision::Denied(DenialReason::UnsupportedVersion {
            supported: entry.version,
        });
    }
    if !entry.permits_ingress(ingress) {
        return AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress });
    }
    AuthorityDecision::Listed(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rights::ActionRight;

    fn entry(name: &str) -> &'static MethodEntry {
        REGISTRY
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the registry"))
    }

    /// A local caller's use of a method is held to the owner's lease, except the eleven methods of a
    /// session's own tooling (two of which also require ownership of the resource they name), what
    /// recovers the host, and what only ends access. Stated as outcomes and not as the predicate.
    #[test]
    fn a_local_caller_is_held_to_the_owners_lease_except_for_tooling_recovery_and_ends_of_access() {
        let tooling = [
            Method::QuestionCreate,
            Method::QuestionReadOwn,
            Method::QuestionCancelOwn,
            Method::AlertCreate,
            Method::AgentSignalSet,
            Method::ItemCreate,
            Method::RootEditorEnter,
            Method::RootEditorLeave,
            Method::RootEditorFence,
            Method::RootEofDetach,
            Method::RootCommandAccepted,
        ];
        for method in &tooling {
            assert_eq!(local_hold(*method), LocalHold::Free, "{method}");
        }
        let free: Vec<Method> = Method::ALL
            .iter()
            .copied()
            .filter(|method| local_hold(*method) == LocalHold::Free)
            .collect();
        assert_eq!(
            free.len(),
            tooling.len() + LOCAL_RECOVERY.len(),
            "nothing is free but the tooling and the recovery list: {free:?}"
        );
        for method in LOCAL_RECOVERY {
            assert!(
                method.entry().permits_ingress(ActorIngress::LocalIpc),
                "{method} is a recovery method a local caller can reach"
            );
        }
        for held in [
            Method::SessionRead,
            Method::SessionCreate,
            Method::InputWrite,
            Method::EventsSubscribe,
            Method::ProjectRead,
            Method::WorkspaceRead,
            Method::PairInvite,
            Method::WorkflowRun,
            Method::PluginActionInvoke,
            Method::OrganisationEnrol,
        ] {
            assert_eq!(local_hold(held), LocalHold::Held, "{held}");
        }
    }

    fn unconditional(name: &str) -> Vec<ActionRight> {
        let mut rights: Vec<ActionRight> = entry(name).unconditional_rights().collect();
        rights.sort_unstable();
        rights
    }

    /// Section 23's "Exact method-to-right mappings are required in section 23", stated here as
    /// the mapping itself. A method whose required right changes has to change this table too,
    /// which is the point: an authority check that quietly stops asking for a right is the failure
    /// this guards against.
    const MAPPING: &[(&str, &[ActionRight])] = &[
        // Input. Every one of them types, so every one of them needs the right that exposes the
        // shell user's account.
        ("input.acquire", &[ActionRight::TerminalInput]),
        ("input.release", &[ActionRight::TerminalInput]),
        ("input.interrupt", &[ActionRight::TerminalInput]),
        ("input.write", &[ActionRight::TerminalInput]),
        ("input.paste_path", &[ActionRight::TerminalInput]),
        ("shell.launch", &[ActionRight::TerminalInput]),
        ("shell.launch.commands.list", &[ActionRight::HostManage]),
        ("shell.launch.commands.save", &[ActionRight::HostManage]),
        ("shell.launch.commands.remove", &[ActionRight::HostManage]),
        // Attachments. Transfer and palette each need their own explicit right; observation needs
        // only the view.
        (
            "terminal.geometry.transfer",
            &[ActionRight::TerminalGeometryTransfer],
        ),
        ("terminal.palette.set", &[ActionRight::TerminalPalette]),
        ("session.attach", &[ActionRight::SessionView]),
        // Agent mutations: prompt, queue and steer share one right; cancel and approval have their
        // own, so a grant that may stop a turn cannot start one.
        ("agent.prompt.submit", &[ActionRight::AgentPrompt]),
        ("agent.prompt.queue", &[ActionRight::AgentPrompt]),
        ("agent.turn.steer", &[ActionRight::AgentPrompt]),
        ("agent.turn.cancel", &[ActionRight::AgentCancel]),
        (
            "agent.approval.respond",
            &[ActionRight::AgentApprovalRespond],
        ),
        // Questions: reading is a view, answering and cancelling are the answer right.
        ("question.read", &[ActionRight::SessionView]),
        ("question.answer", &[ActionRight::QuestionRespond]),
        ("question.cancel", &[ActionRight::QuestionRespond]),
        // Sessions: create, close and rename are three rights, not one.
        ("session.create", &[ActionRight::SessionCreate]),
        ("session.close", &[ActionRight::SessionClose]),
        ("session.external.start", &[ActionRight::HostManage]),
        ("session.rename", &[ActionRight::SessionRename]),
        // Changes and diffs: content is a read, applying is a write, capture and materialisation
        // are their own.
        ("diff.read", &[ActionRight::FilesRead]),
        ("diff.apply", &[ActionRight::FilesApplyDiff]),
        ("diff.revert", &[ActionRight::FilesApplyDiff]),
        ("changeset.capture", &[ActionRight::ChangesetCreate]),
        ("changeset.materialize", &[ActionRight::WorkspaceManage]),
        // Workspaces: view and read never imply deletion.
        ("workspace.create", &[ActionRight::WorkspaceManage]),
        ("workspace.remove", &[ActionRight::WorkspaceManage]),
        // Project repositories.
        ("project.init", &[ActionRight::ProjectCreate]),
        ("project.clone", &[ActionRight::ProjectCreate]),
        ("project.adopt", &[ActionRight::ProjectCreate]),
        // The owner's filesystem policy: authorising a directory, withdrawing one and binding a
        // repository to the location it is read through are all host management.
        ("project.location.list", &[ActionRight::HostManage]),
        ("project.location.authorise", &[ActionRight::HostManage]),
        ("project.location.withdraw", &[ActionRight::HostManage]),
        ("project.location.attach", &[ActionRight::HostManage]),
        // Host configuration: devices, catalogues, plugins.
        ("device.list", &[ActionRight::HostManage]),
        ("device.revoke", &[ActionRight::HostManage]),
        ("catalogue.add", &[ActionRight::HostManage]),
        ("plugin.install", &[ActionRight::HostManage]),
        ("plugin.setup", &[ActionRight::HostManage]),
        // Where notifications go: an external destination's credential decides who reads what
        // it delivers.
        ("delivery.destination.configure", &[ActionRight::HostManage]),
        ("delivery.destination.remove", &[ActionRight::HostManage]),
        ("delivery.destination.list", &[ActionRight::HostManage]),
        (
            "delivery.destination.secret.set",
            &[ActionRight::HostManage],
        ),
        // The login a proxy asks for decides who is reached through it.
        ("network.proxy_login.set", &[ActionRight::HostManage]),
        ("network.proxy_login.clear", &[ActionRight::HostManage]),
        // The key a voice call on the owner's own account spends: setting or removing it is host
        // management, at this machine.
        ("voice.credential.set", &[ActionRight::HostManage]),
        ("voice.credential.remove", &[ActionRight::HostManage]),
        ("voice.credential.forget_calls", &[ActionRight::HostManage]),
        // Privacy mode: switching this host's retention, and reading what it kept and what left.
        ("privacy.set", &[ActionRight::HostManage]),
        ("privacy.status", &[ActionRight::HostManage]),
        ("privacy.retained.delete", &[ActionRight::HostManage]),
        // The person at this machine ends the wait a restored policy puts on every remote grant.
        ("host.policy.confirm", &[ActionRight::HostManage]),
        // Stopping this host's control daemon on its local socket: the daemon is the host's own.
        ("host.stop", &[ActionRight::HostManage]),
        // This host's own sign-in to the managed account service: whose balance a phone's call
        // spends is the owner's choice at this machine.
        ("account.sign_in", &[ActionRight::HostManage]),
        ("account.sign_out", &[ActionRight::HostManage]),
        ("account.status", &[ActionRight::HostManage]),
        // The same, for the storage service this host's owner runs: a second account at that
        // service, which the host presents to nothing else.
        ("account.storage_sign_in", &[ActionRight::HostManage]),
        ("account.storage_sign_out", &[ActionRight::HostManage]),
        ("account.storage_status", &[ActionRight::HostManage]),
        // Reading what the managed storage service holds for a restore, with this host's account.
        ("backup.read", &[ActionRight::HostManage]),
        // Setting this host's backups up and reading where they stand, at the host itself.
        ("backup.status", &[ActionRight::HostManage]),
        // The newest backup generation this host's storage service accepted, for an owner's device
        // to keep.
        ("backup.checkpoint", &[ActionRight::HostManage]),
        ("backup.enable", &[ActionRight::HostManage]),
        ("backup.bundle.write", &[ActionRight::HostManage]),
        // Session descriptions: reading what is offered, and the two changes an owner makes.
        ("description.setup", &[ActionRight::HostManage]),
        ("description.configure", &[ActionRight::HostManage]),
        ("description.download", &[ActionRight::HostManage]),
        // File offers: the owner's phone alone, so the owner's right beside the two a guest of a
        // shared session can hold.
        (
            "offer.begin",
            &[
                ActionRight::SessionView,
                ActionRight::FilesRead,
                ActionRight::HostManage,
            ],
        ),
        (
            "offer.acknowledge",
            &[
                ActionRight::SessionView,
                ActionRight::FilesRead,
                ActionRight::HostManage,
            ],
        ),
        // Sharing.
        ("grant.create", &[ActionRight::SessionShare]),
        ("grant.revoke", &[ActionRight::SessionShare]),
        ("grant.list", &[ActionRight::SessionShare]),
        // Automation.
        ("workflow.install", &[ActionRight::AutomationManage]),
        ("workflow.run", &[ActionRight::AutomationManage]),
        // State recovery and agent state: all reads of the session.
        ("events.subscribe", &[ActionRight::SessionView]),
        ("events.snapshot", &[ActionRight::SessionView]),
        ("history.page", &[ActionRight::SessionView]),
        ("history.times", &[ActionRight::SessionView]),
        ("agent.snapshot", &[ActionRight::SessionView]),
        ("agent.approval.inspect", &[ActionRight::SessionView]),
    ];

    /// KR-REQ-23.32: `question.read` needs `session.view`, and answering or cancelling needs
    /// `question.respond`.
    #[test]
    fn every_method_maps_to_exactly_the_rights_section_twenty_three_names() {
        for (name, expected) in MAPPING {
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            assert_eq!(unconditional(name), expected, "{name}");
        }
    }

    #[test]
    fn a_read_never_requires_the_right_that_would_let_somebody_type() {
        for entry in REGISTRY
            .iter()
            .filter(|entry| entry.effect == EffectClass::Read)
        {
            assert!(
                !entry
                    .unconditional_rights()
                    .any(|right| right == ActionRight::TerminalInput),
                "{} is a read that demands terminal input",
                entry.name
            );
        }
    }

    #[test]
    fn every_right_in_the_vocabulary_is_required_by_some_method() {
        for right in ActionRight::ALL {
            assert!(
                REGISTRY.iter().any(|entry| entry
                    .required_rights
                    .iter()
                    .any(|required| required.authority
                        == crate::authority::RequiredAuthority::Right { right: *right })),
                "{right} is in the vocabulary and no method asks for it"
            );
        }
    }

    /// KR-REQ-23.53: a name outside the registry is denied rather than matched to a nearby method.
    #[test]
    fn a_name_that_is_not_in_the_registry_is_denied_rather_than_approximated() {
        for invented in ["terminal.write", "grant.enlarge", "device.trust", "session"] {
            assert!(
                matches!(
                    decide(invented, MethodVersion::V1, ActorIngress::PairedDevice),
                    AuthorityDecision::Denied(_)
                ),
                "{invented} resolved to a method"
            );
        }
    }

    /// KR-REQ-11.26: the record of what a decoder read is a read of the session under
    /// `session.view` and the named-resource history rule, served on the local socket and to a
    /// paired device, whose grant's history scope travels with the read. No other ingress reaches
    /// it.
    #[test]
    fn an_approval_record_is_read_locally_and_by_a_paired_device_under_the_named_resource_rule() {
        let entry = entry("agent.approval.inspect");
        assert_eq!(entry.group, MethodGroup::AgentState);
        assert_eq!(entry.effect, EffectClass::Read);
        assert_eq!(entry.history_filter, HistoryFilter::NamedCurrentResources);
        let served = [ActorIngress::LocalIpc, ActorIngress::PairedDevice];
        for ingress in served {
            assert!(
                matches!(
                    decide("agent.approval.inspect", MethodVersion::V1, ingress),
                    AuthorityDecision::Listed(_)
                ),
                "{ingress:?}"
            );
        }
        for ingress in ActorIngress::ALL
            .iter()
            .copied()
            .filter(|ingress| !served.contains(ingress))
        {
            assert_eq!(
                decide("agent.approval.inspect", MethodVersion::V1, ingress),
                AuthorityDecision::Denied(DenialReason::ForbiddenIngress { ingress }),
                "{ingress:?}"
            );
        }
    }

    /// KR-REQ-06.10: capability evidence never stands in for a right.
    #[test]
    fn a_capability_requirement_is_never_a_substitute_for_a_right() {
        // Every method that requires capability evidence also states the rights it needs. A
        // capability says a binding could do something; whether it may is the grant's answer.
        for entry in REGISTRY
            .iter()
            .filter(|entry| entry.effect == EffectClass::Write)
            .filter(|entry| !matches!(entry.capability, CapabilityRequirement::None))
        {
            assert!(
                !entry.required_rights.is_empty(),
                "{} demands capability evidence and no authority at all",
                entry.name
            );
        }
    }
}
