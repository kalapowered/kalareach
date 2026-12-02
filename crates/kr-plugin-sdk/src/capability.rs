//! Requested capabilities and capability evidence.
//!
//! Two different things share the word "capability" in section 11, and keeping them apart is the
//! point of this module.
//!
//! A **requested capability** is what a package asks a repository and an installation to permit.
//! The vocabulary is closed: [`PluginCapability`]. Enrolling a repository sets a ceiling, so
//! thousands of passive downloads do not become thousands of permission prompts, and the default
//! ceiling is metadata matching, declarative presentation and already-authorised broker semantic
//! events. Everything else needs an explicit package or repository grant, and a new executable
//! bridge or an increase in privilege needs an explicit installation grant.
//!
//! **Capability evidence** is what a host currently knows about whether something works here:
//! [`CapabilityEvidence`]. Evidence is never authority. A signed compatibility record says a
//! version behaves a certain way; it does not say this host has permission, and it does not
//! establish a live binding. The validator enforces that distinction rather than leaving it to
//! prose.

use kr_protocol::capability::{
    Digest, Identity, Reason, Record, Rule, Source, State, Subject, Trigger, Version, View,
    ViewError, Violation,
};
use kr_protocol::ids::{CapabilityId, CapabilityRevision, EnvironmentId};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::digest::PayloadDigest;
use crate::effect::ActionRight;
use crate::ids::{PluginId, PublisherId};
use crate::text::{DisabledReason, Label, Summary};
use crate::version::PackageVersion;

/// One capability a package may request.
///
/// The vocabulary is closed. A package that needs an effect not listed here is rejected, not
/// approximated under a neighbouring name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginCapability {
    /// Match installed executables and distributions against the manifest's rules.
    #[serde(rename = "metadata.match")]
    MetadataMatch,
    /// Contribute declarative document nodes and controls.
    #[serde(rename = "presentation.declarative")]
    DeclarativePresentation,
    /// Receive broker semantic events the actor is already authorised to see.
    #[serde(rename = "broker.semantic_events")]
    BrokerSemanticEvents,
    /// Read the raw terminal byte stream.
    #[serde(rename = "terminal.stream")]
    TerminalStream,
    /// Read the retained transcript tail.
    #[serde(rename = "terminal.transcript_tail")]
    TranscriptTail,
    /// Write bytes into the terminal.
    #[serde(rename = "terminal.input")]
    TerminalInput,
    /// Read files through the broker's file grant.
    #[serde(rename = "filesystem.read")]
    FilesystemRead,
    /// Open outbound network connections through the broker.
    #[serde(rename = "network.outbound")]
    NetworkOutbound,
    /// Observe process state through the broker.
    #[serde(rename = "process.observe")]
    ProcessObserve,
    /// Prepare prompts, cancellations and attachments against the bound upstream execution.
    #[serde(rename = "upstream.action")]
    UpstreamAction,
    /// Interpret native requests from the bound upstream into proposed approval resources.
    #[serde(rename = "approval.decode")]
    ApprovalDecode,
    /// Encode a validated decision as a response to a pending native request.
    #[serde(rename = "approval.respond")]
    ApprovalRespond,
    /// Install files into an application's documented native plugin or hook location.
    #[serde(rename = "native_bridge.install")]
    NativeBridgeInstall,
    /// Add the flags and set the variables the package's command integration declares to an
    /// interactive invocation of its command in a managed root shell, and, where it declares a
    /// backend, start that backend for a plain launch of the terminal.
    #[serde(rename = "command_integration.launch")]
    CommandIntegrationLaunch,
    /// Run the application's own executable with the arguments the package's launch probe
    /// declares, before a launch the host starts and whenever the host's diagnostics are read, and
    /// read the mode the application runs in from what it prints.
    #[serde(rename = "launch.probe")]
    LaunchProbe,
}

impl PluginCapability {
    /// Every capability, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::MetadataMatch,
        Self::DeclarativePresentation,
        Self::BrokerSemanticEvents,
        Self::TerminalStream,
        Self::TranscriptTail,
        Self::TerminalInput,
        Self::FilesystemRead,
        Self::NetworkOutbound,
        Self::ProcessObserve,
        Self::UpstreamAction,
        Self::ApprovalDecode,
        Self::ApprovalRespond,
        Self::NativeBridgeInstall,
        Self::CommandIntegrationLaunch,
        Self::LaunchProbe,
    ];

    /// The capabilities a newly enrolled repository permits without any further grant.
    pub const DEFAULT_REPOSITORY_CEILING: &'static [Self] = &[
        Self::MetadataMatch,
        Self::DeclarativePresentation,
        Self::BrokerSemanticEvents,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MetadataMatch => "metadata.match",
            Self::DeclarativePresentation => "presentation.declarative",
            Self::BrokerSemanticEvents => "broker.semantic_events",
            Self::TerminalStream => "terminal.stream",
            Self::TranscriptTail => "terminal.transcript_tail",
            Self::TerminalInput => "terminal.input",
            Self::FilesystemRead => "filesystem.read",
            Self::NetworkOutbound => "network.outbound",
            Self::ProcessObserve => "process.observe",
            Self::UpstreamAction => "upstream.action",
            Self::ApprovalDecode => "approval.decode",
            Self::ApprovalRespond => "approval.respond",
            Self::NativeBridgeInstall => "native_bridge.install",
            Self::CommandIntegrationLaunch => "command_integration.launch",
            Self::LaunchProbe => "launch.probe",
        }
    }

    /// Returns true when the default repository ceiling already permits this capability.
    #[must_use]
    pub fn within_default_ceiling(self) -> bool {
        Self::DEFAULT_REPOSITORY_CEILING.contains(&self)
    }

    /// Returns true when granting this capability always needs an explicit installation grant.
    ///
    /// These are the capabilities nobody gets by default under any repository ceiling: an
    /// executable bridge that runs under the application's own permissions, a command integration
    /// that changes how an application runs, anything that writes, and the trust to interpret or
    /// answer native requests.
    ///
    /// This is the floor, not the whole rule. Section 11 also requires an explicit grant for any
    /// *increase* over what was previously granted, which compares two capability sets rather than
    /// asking about one capability. A host uses [`Self::within_default_ceiling`] and this method to
    /// decide what a fresh installation needs, and compares against the previous grant to decide
    /// what an upgrade needs.
    #[must_use]
    pub fn requires_installation_grant(self) -> bool {
        matches!(
            self,
            Self::NativeBridgeInstall
                | Self::CommandIntegrationLaunch
                | Self::LaunchProbe
                | Self::TerminalInput
                | Self::FilesystemRead
                | Self::NetworkOutbound
                | Self::ApprovalDecode
                | Self::ApprovalRespond
        )
    }

    /// Returns the grant right the host must hold before this capability can do anything.
    ///
    /// `None` means the capability adds no action right of its own: it either stays inside the
    /// default ceiling or it is an interpretation trust that the broker records separately from
    /// the action vocabulary.
    #[must_use]
    pub const fn required_right(self) -> Option<ActionRight> {
        match self {
            Self::MetadataMatch
            | Self::DeclarativePresentation
            | Self::BrokerSemanticEvents
            | Self::ProcessObserve
            | Self::ApprovalDecode
            | Self::NativeBridgeInstall
            | Self::CommandIntegrationLaunch
            | Self::LaunchProbe => None,
            Self::TerminalStream | Self::TranscriptTail => Some(ActionRight::SessionView),
            Self::TerminalInput => Some(ActionRight::TerminalInput),
            Self::FilesystemRead => Some(ActionRight::FilesRead),
            Self::NetworkOutbound => Some(ActionRight::HostManage),
            Self::UpstreamAction => Some(ActionRight::AgentPrompt),
            Self::ApprovalRespond => Some(ActionRight::AgentApprovalRespond),
        }
    }

    /// Returns true when every release that asks for this capability needs the owner's own
    /// confirmation of that exact release, whatever an earlier release was granted.
    ///
    /// Section 10 makes granting an executable or native-bridge capability the owner's decision.
    /// What these three do is carried by the release itself, so it can change with every release
    /// while the capability's name stays the same: a native bridge's files run under the
    /// application's own permissions, a command integration's flags and variables change how the
    /// application runs, and a launch probe's arguments are what the host runs the application's
    /// own executable with. A grant held from an earlier release says nothing about this one.
    #[must_use]
    pub const fn confirmed_on_every_release(self) -> bool {
        matches!(
            self,
            Self::NativeBridgeInstall | Self::CommandIntegrationLaunch | Self::LaunchProbe
        )
    }
}

impl core::fmt::Display for PluginCapability {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl JsonSchema for PluginCapability {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "PluginCapability".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::PluginCapability".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let names: Vec<&str> = Self::ALL.iter().map(|value| value.as_str()).collect();
        schemars::json_schema!({
            "type": "string",
            "enum": names,
            "description": "One capability a package may request. The vocabulary is closed."
        })
    }
}

/// A capability a package asks for, with the reason a reviewer and a user read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct CapabilityRequest {
    /// The requested capability.
    pub capability: PluginCapability,
    /// Why the package needs it. Shown in the installation grant.
    pub reason: Summary,
}

/// What a host currently knows about one capability on one subject.
///
/// Runtime states distinguish the reasons something does not work, because "unavailable" alone
/// sends a person to the wrong fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    /// Tested here and working.
    QualifiedAvailable,
    /// This version was qualified, and this host has not been checked.
    ///
    /// Signed qualification data ships as immutable catalogue artefacts, separately from host
    /// binaries. It says how a version behaves. It cannot say that this host has permission or a
    /// live binding, so it gets its own state rather than borrowing the one that means "works
    /// here".
    VersionQualified,
    /// The application, bridge or component is not installed.
    MissingInstallation,
    /// The operating system or the user has not granted the permission it needs.
    PermissionRequired,
    /// The installed version cannot support it.
    Incompatible,
    /// It worked before and does not right now.
    TemporarilyUnavailable,
    /// No evidence has been gathered.
    NotTested,
}

impl CapabilityState {
    /// Returns true when the host may dispatch an action that depends on this capability.
    ///
    /// Only the host-qualified state is usable. [`Self::VersionQualified`] is not: it describes a
    /// version, not this machine. Being usable still says nothing about authority, and the grant
    /// check happens separately and always.
    #[must_use]
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::QualifiedAvailable)
    }

    /// Returns true when this state reports something working rather than something missing.
    #[must_use]
    pub const fn is_positive(self) -> bool {
        matches!(self, Self::QualifiedAvailable | Self::VersionQualified)
    }
}

/// Where a capability record came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// A bounded disclosed probe with declared effects, run on this host.
    HostProbe,
    /// A live binding that performed the operation on this host.
    LiveBinding,
    /// A signed compatibility record shipped in the catalogue.
    ///
    /// This is evidence about a version. It is not proof that this host has permission, and it
    /// cannot by itself establish [`CapabilityState::QualifiedAvailable`].
    SignedRecord,
    /// The package's own declaration, believed only for negative states.
    PackageDeclaration,
}

impl EvidenceSource {
    /// Returns true when this source can establish that a capability works on this host.
    #[must_use]
    pub const fn can_establish_qualified(self) -> bool {
        matches!(self, Self::HostProbe | Self::LiveBinding)
    }

    /// Returns true when this source can establish that a version was qualified.
    ///
    /// A package's own declaration cannot: a package saying its capabilities work is the claim
    /// under review, not evidence for it.
    #[must_use]
    pub const fn can_establish_version_qualified(self) -> bool {
        matches!(
            self,
            Self::HostProbe | Self::LiveBinding | Self::SignedRecord
        )
    }
}

/// What the evidence is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct EvidenceSubject {
    /// The environment the evidence was gathered in.
    pub environment_id: EnvironmentId,
    /// The application the evidence is about, where it is about one.
    pub application: Nullable<Label>,
    /// The terminal profile the evidence is about, where it is about one.
    pub terminal: Nullable<Label>,
    /// The desktop session generation the evidence is bound to, where it is bound to one.
    pub desktop_generation: Nullable<Label>,
}

/// The exact identity the evidence was gathered against.
///
/// An installed upgrade does not invalidate an old running process's correctly pinned identity,
/// which is only expressible if the record names the identity rather than the product.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct SubjectIdentity {
    /// The digest of the tested binary, where the subject is a binary.
    pub binary_digest: Nullable<PayloadDigest>,
    /// The version of the tested schema or protocol, where the subject is one.
    pub schema_version: Nullable<PackageVersion>,
    /// The package the evidence is about, where it is about one.
    pub plugin_id: Nullable<PluginId>,
    /// The digest of that package's manifest.
    pub package_digest: Nullable<PayloadDigest>,
    /// The publisher whose signed record supplied the evidence, where one did.
    pub publisher_id: Nullable<PublisherId>,
    /// The digest of the signed qualification profile the evidence came from, where one did.
    pub profile_digest: Nullable<PayloadDigest>,
    /// The binding the evidence was gathered through, where a live binding gathered it.
    ///
    /// An installed upgrade does not invalidate an old running process's correctly pinned
    /// identity, which is only expressible if the record names the binding rather than the
    /// package.
    pub binding_revision: Nullable<CapabilityRevision>,
}

/// What makes a capability record stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvalidationTrigger {
    /// The tested binary changed.
    BinaryChanged,
    /// The active binding changed.
    BindingChanged,
    /// The upstream schema or protocol version changed.
    SchemaChanged,
    /// An operating-system permission changed.
    OsPermissionChanged,
    /// The desktop session generation changed.
    DesktopGenerationChanged,
    /// A signed profile in the catalogue changed.
    ProfileChanged,
}

impl JsonSchema for InvalidationTrigger {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "InvalidationTrigger".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::InvalidationTrigger".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": [
                "binary_changed",
                "binding_changed",
                "schema_changed",
                "os_permission_changed",
                "desktop_generation_changed",
                "profile_changed"
            ],
            "description": "What makes a capability record stale."
        })
    }
}

/// One capability evidence record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct CapabilityEvidence {
    /// The versioned capability this record is about.
    pub capability_id: CapabilityId,
    /// The capability version.
    pub capability_version: PackageVersion,
    /// What the record is about.
    pub subject: EvidenceSubject,
    /// The exact identity the evidence was gathered against.
    pub identity: SubjectIdentity,
    /// The current revision of this record.
    pub revision: CapabilityRevision,
    /// The current state.
    pub state: CapabilityState,
    /// Where the record came from.
    pub source: EvidenceSource,
    /// What makes it stale.
    pub invalidated_by: CanonicalSet<InvalidationTrigger>,
    /// The user-facing reason, required whenever the state is not usable.
    pub disabled_reason: Nullable<DisabledReason>,
    /// When the record was gathered.
    pub observed_at: TimestampMs,
}

/// A capability evidence record that breaks one of the section 11 rules.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    /// A signed catalogue record or a package declaration claimed the capability works here.
    #[error("{source_name} evidence cannot establish that a capability is qualified on this host")]
    UnqualifiedSource {
        /// The source that overreached.
        source_name: &'static str,
    },
    /// A package's own declaration claimed a positive result.
    #[error("a package declaration cannot establish that a capability was qualified")]
    DeclaredQualification,
    /// A record named no profile to invalidate it against.
    #[error("a record from a signed profile must name the profile's digest")]
    MissingProfileIdentity,
    /// An unusable state carried no reason for a person to read.
    #[error("state {state:?} needs a user-facing disabled reason")]
    MissingDisabledReason {
        /// The state that needed a reason.
        state: CapabilityState,
    },
    /// The record named nothing that could make it stale.
    #[error("a capability record must name at least one invalidation trigger")]
    NoInvalidationTrigger,
}

impl CapabilityEvidence {
    /// Checks the rules a capability record must satisfy.
    ///
    /// # Errors
    ///
    /// Returns [`EvidenceError`] when a signed or declared record claims a host result it cannot
    /// establish, when an unusable state carries no user-facing reason, or when nothing would ever
    /// invalidate the record.
    pub fn validate(&self) -> Result<(), EvidenceError> {
        match Record::from(self).first_violation(&VALIDATE_ORDER) {
            None => Ok(()),
            Some(Violation::DeclaredQualification) => Err(EvidenceError::DeclaredQualification),
            Some(Violation::MissingProfileIdentity) => Err(EvidenceError::MissingProfileIdentity),
            Some(Violation::UnqualifiedSource { .. }) => Err(EvidenceError::UnqualifiedSource {
                source_name: match self.source {
                    EvidenceSource::SignedRecord => "signed catalogue",
                    EvidenceSource::PackageDeclaration => "package declaration",
                    EvidenceSource::HostProbe | EvidenceSource::LiveBinding => unreachable!(
                        "a host probe and a live binding can establish a qualified state"
                    ),
                },
            }),
            Some(Violation::MissingReason { .. }) => {
                Err(EvidenceError::MissingDisabledReason { state: self.state })
            }
            Some(Violation::NoInvalidation) => Err(EvidenceError::NoInvalidationTrigger),
        }
    }
}

/// The order in which this shape reports the rule a record breaks first.
const VALIDATE_ORDER: [Rule; 5] = [
    Rule::DeclaredQualification,
    Rule::MissingProfileIdentity,
    Rule::UnqualifiedSource,
    Rule::MissingReason,
    Rule::NoInvalidation,
];

const fn record_state(state: CapabilityState) -> State {
    match state {
        CapabilityState::QualifiedAvailable => State::QualifiedAvailable,
        CapabilityState::VersionQualified => State::VersionQualified,
        CapabilityState::MissingInstallation => State::MissingInstallation,
        CapabilityState::PermissionRequired => State::PermissionRequired,
        CapabilityState::Incompatible => State::Incompatible,
        CapabilityState::TemporarilyUnavailable => State::TemporarilyUnavailable,
        CapabilityState::NotTested => State::NotTested,
    }
}

const fn state_of(state: State) -> CapabilityState {
    match state {
        State::QualifiedAvailable => CapabilityState::QualifiedAvailable,
        State::VersionQualified => CapabilityState::VersionQualified,
        State::MissingInstallation => CapabilityState::MissingInstallation,
        State::PermissionRequired => CapabilityState::PermissionRequired,
        State::Incompatible => CapabilityState::Incompatible,
        State::TemporarilyUnavailable => CapabilityState::TemporarilyUnavailable,
        State::NotTested => CapabilityState::NotTested,
    }
}

const fn record_source(source: EvidenceSource) -> Source {
    match source {
        EvidenceSource::HostProbe => Source::HostProbe,
        EvidenceSource::LiveBinding => Source::LiveBinding,
        EvidenceSource::SignedRecord => Source::SignedRecord,
        EvidenceSource::PackageDeclaration => Source::PackageDeclaration,
    }
}

const fn record_trigger(trigger: InvalidationTrigger) -> Trigger {
    match trigger {
        InvalidationTrigger::BinaryChanged => Trigger::BinaryChanged,
        InvalidationTrigger::BindingChanged => Trigger::BindingChanged,
        InvalidationTrigger::SchemaChanged => Trigger::SchemaChanged,
        InvalidationTrigger::OsPermissionChanged => Trigger::OsPermissionChanged,
        InvalidationTrigger::DesktopGenerationChanged => Trigger::DesktopGenerationChanged,
        InvalidationTrigger::ProfileChanged => Trigger::ProfileChanged,
    }
}

/// Reads a digest as the record holds it.
fn record_digest(digest: &Nullable<PayloadDigest>) -> Option<Digest256> {
    digest
        .0
        .map(|digest| Digest256::from_bytes(*digest.as_bytes()))
}

impl From<&CapabilityEvidence> for Record {
    fn from(evidence: &CapabilityEvidence) -> Self {
        let text =
            |label: &Nullable<Label>| label.0.as_ref().map(|label| label.as_str().to_owned());
        let identity = &evidence.identity;
        Self {
            capability_id: evidence.capability_id.clone(),
            capability_version: Version::Text(evidence.capability_version.to_string()),
            subject: Subject {
                environment_id: Some(evidence.subject.environment_id),
                application: text(&evidence.subject.application),
                terminal: text(&evidence.subject.terminal),
                desktop_generation: text(&evidence.subject.desktop_generation),
                ..Subject::default()
            },
            revision: evidence.revision,
            state: record_state(evidence.state),
            source: record_source(evidence.source),
            identity: Identity {
                binary_digest: record_digest(&identity.binary_digest),
                schema_version: identity.schema_version.0.as_ref().map(ToString::to_string),
                plugin_id: identity
                    .plugin_id
                    .0
                    .as_ref()
                    .map(|id| id.as_str().to_owned()),
                package_digest: record_digest(&identity.package_digest).map(Digest::Bytes),
                publisher_id: identity
                    .publisher_id
                    .0
                    .as_ref()
                    .map(|id| id.as_str().to_owned()),
                profile_digest: record_digest(&identity.profile_digest).map(Digest::Bytes),
                binding_revision: identity.binding_revision.0.map(CapabilityRevision::get),
                ..Identity::default()
            },
            invalidated_by: evidence
                .invalidated_by
                .iter()
                .copied()
                .map(record_trigger)
                .collect(),
            disabled_reason: evidence
                .disabled_reason
                .0
                .as_ref()
                .map(|reason| Reason::Plain(reason.as_str().to_owned())),
            observed_at: evidence.observed_at,
        }
    }
}

const fn state_name(state: State) -> CapabilityState {
    state_of(state)
}

const fn source_of(source: Source) -> Option<EvidenceSource> {
    match source {
        Source::HostProbe => Some(EvidenceSource::HostProbe),
        Source::LiveBinding => Some(EvidenceSource::LiveBinding),
        Source::SignedRecord => Some(EvidenceSource::SignedRecord),
        Source::PackageDeclaration => Some(EvidenceSource::PackageDeclaration),
        Source::PlatformQuery | Source::NotProbed => None,
    }
}

const fn trigger_of(trigger: Trigger) -> Option<InvalidationTrigger> {
    match trigger {
        Trigger::BinaryChanged => Some(InvalidationTrigger::BinaryChanged),
        Trigger::BindingChanged => Some(InvalidationTrigger::BindingChanged),
        Trigger::SchemaChanged => Some(InvalidationTrigger::SchemaChanged),
        Trigger::OsPermissionChanged => Some(InvalidationTrigger::OsPermissionChanged),
        Trigger::DesktopGenerationChanged => Some(InvalidationTrigger::DesktopGenerationChanged),
        Trigger::ProfileChanged => Some(InvalidationTrigger::ProfileChanged),
        Trigger::WorkerProfile => None,
    }
}

fn invalid(member: &'static str, text: &str) -> ViewError {
    ViewError::Invalid {
        view: View::Sdk,
        member,
        text: text.to_owned(),
    }
}

fn label_of(member: &'static str, text: &Option<String>) -> Result<Nullable<Label>, ViewError> {
    Ok(Nullable(
        text.as_deref()
            .map(|text| Label::new(text).map_err(|_| invalid(member, text)))
            .transpose()?,
    ))
}

fn payload_digest(digest: &Option<Digest256>) -> Nullable<PayloadDigest> {
    Nullable(digest.map(|digest| PayloadDigest::from_bytes(*digest.as_bytes())))
}

/// A package or profile digest of the record, for the SDK's shape, which carries only 32 bytes.
fn named_digest(
    member: &'static str,
    digest: &Option<Digest>,
) -> Result<Nullable<PayloadDigest>, ViewError> {
    let bytes = digest
        .as_ref()
        .map(|digest| {
            digest
                .bytes()
                .ok_or_else(|| invalid(member, &digest.to_text()))
        })
        .transpose()?;
    Ok(payload_digest(&bytes))
}

impl TryFrom<&Record> for CapabilityEvidence {
    type Error = ViewError;

    fn try_from(record: &Record) -> Result<Self, ViewError> {
        let view = View::Sdk;
        let environment_id = record
            .subject
            .environment_id
            .ok_or(ViewError::NoEnvironment { view })?;
        let version = match &record.capability_version {
            Version::Text(text) => PackageVersion::parse(text)
                .map_err(|_| ViewError::NotSemver { text: text.clone() })?,
            Version::Number(_) => return Err(ViewError::NumberVersion { view }),
        };
        let disabled_reason = match &record.disabled_reason {
            None => Nullable::null(),
            Some(Reason::Plain(text)) => Nullable::some(
                DisabledReason::new(text).map_err(|_| invalid("disabled_reason", text))?,
            ),
            Some(Reason::Composed(_)) => return Err(ViewError::ComposedReason { view }),
        };
        let identity = &record.identity;
        let schema_version = identity
            .schema_version
            .as_deref()
            .map(|text| PackageVersion::parse(text).map_err(|_| invalid("schema_version", text)))
            .transpose()?;
        let plugin_id = identity
            .plugin_id
            .as_deref()
            .map(|text| PluginId::new(text).map_err(|_| invalid("plugin_id", text)))
            .transpose()?;
        let publisher_id = identity
            .publisher_id
            .as_deref()
            .map(|text| PublisherId::new(text).map_err(|_| invalid("publisher_id", text)))
            .transpose()?;
        let invalidated_by = record
            .invalidated_by
            .iter()
            .map(|trigger| {
                trigger_of(*trigger).ok_or(ViewError::Trigger {
                    view,
                    trigger: *trigger,
                })
            })
            .collect::<Result<CanonicalSet<_>, _>>()?;
        Ok(Self {
            capability_id: record.capability_id.clone(),
            capability_version: version,
            subject: EvidenceSubject {
                environment_id,
                application: label_of("application", &record.subject.application)?,
                terminal: label_of("terminal", &record.subject.terminal)?,
                desktop_generation: label_of(
                    "desktop_generation",
                    &record.subject.desktop_generation,
                )?,
            },
            identity: SubjectIdentity {
                binary_digest: payload_digest(&identity.binary_digest),
                schema_version: Nullable(schema_version),
                plugin_id: Nullable(plugin_id),
                package_digest: named_digest("package_digest", &identity.package_digest)?,
                publisher_id: Nullable(publisher_id),
                profile_digest: named_digest("profile_digest", &identity.profile_digest)?,
                binding_revision: Nullable(identity.binding_revision.map(CapabilityRevision::new)),
            },
            revision: record.revision,
            state: state_name(record.state),
            source: source_of(record.source).ok_or(ViewError::Source {
                view,
                evidence_source: record.source,
            })?,
            invalidated_by,
            disabled_reason,
            observed_at: record.observed_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(state: CapabilityState, source: EvidenceSource) -> CapabilityEvidence {
        CapabilityEvidence {
            capability_id: CapabilityId::new("agent.approval.respond/1").expect("valid id"),
            capability_version: PackageVersion::parse("1.0.0").expect("valid version"),
            subject: EvidenceSubject {
                environment_id: EnvironmentId::new(kr_protocol::scalars::Uuid::NIL),
                application: Nullable(Some(Label::new("Codex").expect("valid label"))),
                terminal: Nullable(None),
                desktop_generation: Nullable(None),
            },
            identity: SubjectIdentity {
                binary_digest: Nullable(Some(PayloadDigest::of(b"codex"))),
                schema_version: Nullable(None),
                plugin_id: Nullable(None),
                package_digest: Nullable(None),
                publisher_id: Nullable(None),
                profile_digest: Nullable(match source {
                    EvidenceSource::SignedRecord => Some(PayloadDigest::of(b"profile")),
                    _ => None,
                }),
                binding_revision: Nullable(None),
            },
            revision: CapabilityRevision::new(4),
            state,
            source,
            invalidated_by: [InvalidationTrigger::BinaryChanged].into_iter().collect(),
            disabled_reason: Nullable(if state.is_usable() {
                None
            } else {
                Some(DisabledReason::new("Codex is not installed").expect("valid reason"))
            }),
            observed_at: TimestampMs::new(1_760_000_000_000),
        }
    }

    #[test]
    fn a_signed_record_cannot_claim_a_host_result() {
        let record = evidence(
            CapabilityState::QualifiedAvailable,
            EvidenceSource::SignedRecord,
        );
        assert!(matches!(
            record.validate(),
            Err(EvidenceError::UnqualifiedSource { .. })
        ));
        let probed = evidence(
            CapabilityState::QualifiedAvailable,
            EvidenceSource::HostProbe,
        );
        assert_eq!(probed.validate(), Ok(()));
    }

    #[test]
    fn a_signed_record_may_still_report_incompatibility() {
        let record = evidence(CapabilityState::Incompatible, EvidenceSource::SignedRecord);
        assert_eq!(record.validate(), Ok(()));
    }

    #[test]
    fn a_signed_record_may_report_that_a_version_was_qualified() {
        let record = evidence(
            CapabilityState::VersionQualified,
            EvidenceSource::SignedRecord,
        );
        assert_eq!(record.validate(), Ok(()));
        assert!(!record.state.is_usable());
        assert!(record.state.is_positive());
    }

    #[test]
    fn a_package_declaration_cannot_qualify_itself() {
        let record = evidence(
            CapabilityState::VersionQualified,
            EvidenceSource::PackageDeclaration,
        );
        assert_eq!(record.validate(), Err(EvidenceError::DeclaredQualification));
    }

    #[test]
    fn a_signed_record_names_the_profile_it_came_from() {
        let mut record = evidence(
            CapabilityState::VersionQualified,
            EvidenceSource::SignedRecord,
        );
        record.identity.profile_digest = Nullable(None);
        assert_eq!(
            record.validate(),
            Err(EvidenceError::MissingProfileIdentity)
        );
    }

    #[test]
    fn an_unusable_state_needs_a_reason_a_person_can_read() {
        let mut record = evidence(
            CapabilityState::MissingInstallation,
            EvidenceSource::HostProbe,
        );
        record.disabled_reason = Nullable(None);
        assert!(matches!(
            record.validate(),
            Err(EvidenceError::MissingDisabledReason { .. })
        ));
    }

    #[test]
    fn a_record_that_nothing_invalidates_is_rejected() {
        let mut record = evidence(
            CapabilityState::QualifiedAvailable,
            EvidenceSource::LiveBinding,
        );
        record.invalidated_by = CanonicalSet::new();
        assert_eq!(record.validate(), Err(EvidenceError::NoInvalidationTrigger));
    }

    #[test]
    fn the_default_ceiling_is_the_three_passive_capabilities() {
        assert_eq!(PluginCapability::DEFAULT_REPOSITORY_CEILING.len(), 3);
        for capability in PluginCapability::ALL {
            assert_eq!(
                capability.within_default_ceiling(),
                PluginCapability::DEFAULT_REPOSITORY_CEILING.contains(capability)
            );
        }
        assert!(!PluginCapability::TerminalInput.within_default_ceiling());
        assert!(PluginCapability::NativeBridgeInstall.requires_installation_grant());
    }

    #[test]
    fn a_native_bridge_a_command_integration_and_a_launch_probe_are_confirmed_on_every_release() {
        let confirmed: Vec<PluginCapability> = PluginCapability::ALL
            .iter()
            .copied()
            .filter(|capability| capability.confirmed_on_every_release())
            .collect();
        assert_eq!(
            confirmed,
            [
                PluginCapability::NativeBridgeInstall,
                PluginCapability::CommandIntegrationLaunch,
                PluginCapability::LaunchProbe
            ]
        );
        for capability in confirmed {
            assert!(capability.requires_installation_grant(), "{capability}");
            assert!(!capability.within_default_ceiling(), "{capability}");
            assert_eq!(capability.required_right(), None, "{capability}");
        }
    }
}
