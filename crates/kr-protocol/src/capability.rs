//! The one capability record.
//!
//! A capability record says what this host knows about one versioned capability: which subject it
//! is about, which state it is in, where the knowledge came from, what makes it stale and what a
//! person is told when it is not usable. Four shapes carry that statement today: the catalogue's
//! `plugin.capabilities` evidence, the broker's per-installation record, the desktop's record and
//! the SDK's evidence. [`Record`] is the one shape they share, with one vocabulary table (seven
//! states, six sources, seven triggers) and one rule set.
//!
//! In this step `Record` has no serde or schema derive and is no root of a generated schema: the
//! four shapes stay what they are on the wire and in every store. Each shape is a view. A view
//! converts into a [`Record`] and a [`Record`] converts back into the view, and because each view is
//! narrower than the record, the way back refuses what the view cannot say, with a named
//! [`ViewError`]. A view has no place for some members of a record; the way back drops those, as the
//! catalogue's evidence has never carried a binary digest.

use std::fmt;

use crate::broker::{
    InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation, MethodTableVersionText,
};
use crate::catalogue::{
    PluginCapabilityEvidence, PluginCapabilityState, PluginEvidenceSource, PluginEvidenceSubject,
    PluginInvalidationTrigger,
};
use crate::desktop::{
    CapabilityEvidenceSource, CapabilityIdentity, CapabilityInvalidation, CapabilityRecord,
    CapabilityState, CapabilitySubject,
};
use crate::hostinfo::export::Sentence;
use crate::identity::WorkerProfile;
use crate::ids::{
    AgentBindingRevision, ApplicationInstanceId, BrokerBindingId, CapabilityId, CapabilityRevision,
    DesktopSessionId, EnvironmentId, LaunchProfileId, PluginId, PublisherId, SessionId,
};
use crate::scalars::{Digest256, Nullable, TimestampMs, U64};

/// What is known about a capability on this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    /// Qualified here and available now.
    QualifiedAvailable,
    /// This version was qualified, and nothing has established that this host can use it.
    VersionQualified,
    /// The software that would provide it is not installed.
    MissingInstallation,
    /// An operating-system permission is needed first.
    PermissionRequired,
    /// The installed version cannot provide it.
    Incompatible,
    /// It normally works here and does not at the moment.
    TemporarilyUnavailable,
    /// Nothing has established either way.
    NotTested,
}

impl State {
    /// Every state, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::QualifiedAvailable,
        Self::VersionQualified,
        Self::MissingInstallation,
        Self::PermissionRequired,
        Self::Incompatible,
        Self::TemporarilyUnavailable,
        Self::NotTested,
    ];

    /// Returns the stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QualifiedAvailable => "qualified_available",
            Self::VersionQualified => "version_qualified",
            Self::MissingInstallation => "missing_installation",
            Self::PermissionRequired => "permission_required",
            Self::Incompatible => "incompatible",
            Self::TemporarilyUnavailable => "temporarily_unavailable",
            Self::NotTested => "not_tested",
        }
    }

    /// Returns true when an action bound to this capability may be dispatched.
    #[must_use]
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::QualifiedAvailable)
    }
}

impl fmt::Display for State {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Where a capability record came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// A bounded, disclosed probe with declared effects, run by the host.
    HostProbe,
    /// A live binding that performed the operation here.
    LiveBinding,
    /// A signed compatibility record shipped in a catalogue.
    SignedRecord,
    /// The package's own declaration, believed only for a negative state.
    PackageDeclaration,
    /// A platform query about the context itself, with no effect outside this host.
    PlatformQuery,
    /// Nothing has been run.
    NotProbed,
}

impl Source {
    /// Every source, in declaration order.
    pub const ALL: [Self; 6] = [
        Self::HostProbe,
        Self::LiveBinding,
        Self::SignedRecord,
        Self::PackageDeclaration,
        Self::PlatformQuery,
        Self::NotProbed,
    ];

    /// Returns the stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostProbe => "host_probe",
            Self::LiveBinding => "live_binding",
            Self::SignedRecord => "signed_record",
            Self::PackageDeclaration => "package_declaration",
            Self::PlatformQuery => "platform_query",
            Self::NotProbed => "not_probed",
        }
    }

    /// Returns true when this source can establish that a capability works on this host.
    ///
    /// A platform query is not among them in this step: the desktop writes `qualified_available`
    /// from one and never asks this rule, and whether a platform query may establish that state is
    /// decided apart from the record.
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

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What makes a capability record stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Trigger {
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
    /// The execution profile the evidence was gathered under changed.
    WorkerProfile,
}

impl Trigger {
    /// Every trigger, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::BinaryChanged,
        Self::BindingChanged,
        Self::SchemaChanged,
        Self::OsPermissionChanged,
        Self::DesktopGenerationChanged,
        Self::ProfileChanged,
        Self::WorkerProfile,
    ];

    /// Returns the stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BinaryChanged => "binary_changed",
            Self::BindingChanged => "binding_changed",
            Self::SchemaChanged => "schema_changed",
            Self::OsPermissionChanged => "os_permission_changed",
            Self::DesktopGenerationChanged => "desktop_generation_changed",
            Self::ProfileChanged => "profile_changed",
            Self::WorkerProfile => "worker_profile",
        }
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The version of a capability: a contract number or a version text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Version {
    /// The contract number the desktop records.
    Number(u64),
    /// A version as text.
    Text(String),
}

/// What a record is about. Every member is optional, because each shape names some of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subject {
    /// The environment the evidence was gathered in.
    pub environment_id: Option<EnvironmentId>,
    /// The application, where the record is about one.
    pub application: Option<String>,
    /// The application instance, where the record is about one.
    pub application_instance_id: Option<ApplicationInstanceId>,
    /// The terminal profile, where the record is about one.
    pub terminal: Option<String>,
    /// The desktop, where the record is about one.
    pub desktop_session_id: Option<DesktopSessionId>,
    /// The desktop session generation the evidence is bound to, as the catalogue and the SDK name it.
    pub desktop_generation: Option<String>,
    /// The session, where the record is about one.
    pub session_id: Option<SessionId>,
}

/// A package or profile digest as a view wrote it.
///
/// The broker and the SDK carry 32 bytes. The catalogue carries text, which is the lower-case
/// hexadecimal form of 32 bytes or whatever else its producer wrote. The record keeps the text
/// whole, so the catalogue's shape loses nothing through it, and a shape that can only carry bytes
/// refuses the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Digest {
    /// 32 bytes.
    Bytes(Digest256),
    /// Text that is not the lower-case hexadecimal form of 32 bytes. Build one with
    /// [`Digest::from_text`], so that the one form of a digest has one representation.
    Text(String),
}

impl Digest {
    /// Reads the catalogue's text: 32 bytes where it is their lower-case hexadecimal form, and the
    /// text itself otherwise.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        digest_from_hex(text).map_or_else(|| Self::Text(text.to_owned()), Self::Bytes)
    }

    /// Returns the catalogue's text for the digest.
    #[must_use]
    pub fn to_text(&self) -> String {
        match self {
            Self::Bytes(bytes) => digest_hex(bytes),
            Self::Text(text) => text.clone(),
        }
    }

    /// Returns the 32 bytes, where the digest is them.
    #[must_use]
    pub const fn bytes(&self) -> Option<Digest256> {
        match self {
            Self::Bytes(bytes) => Some(*bytes),
            Self::Text(_) => None,
        }
    }

    /// Returns true when the digest names nothing: the empty text.
    #[must_use]
    pub const fn is_blank(&self) -> bool {
        match self {
            Self::Bytes(_) => false,
            Self::Text(text) => text.is_empty(),
        }
    }
}

impl From<Digest256> for Digest {
    fn from(bytes: Digest256) -> Self {
        Self::Bytes(bytes)
    }
}

/// The exact identity a record was gathered against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// The digest of the tested binary.
    pub binary_digest: Option<Digest256>,
    /// The tested binary, by absolute path.
    pub binary: Option<String>,
    /// The binary's identity as the host composed it. A composed sentence keeps its provenance, so
    /// this holds the sentence itself and never its text.
    pub binary_version: Option<Sentence>,
    /// The schema or protocol version the evidence is about.
    pub schema_version: Option<String>,
    /// The package the evidence is about.
    pub plugin_id: Option<String>,
    /// The digest of that package.
    pub package_digest: Option<Digest>,
    /// The publisher whose signed record supplied the evidence.
    pub publisher_id: Option<String>,
    /// The digest of the signed qualification profile the evidence came from. The catalogue's shape
    /// can carry the empty text here, which is a digest that names nothing, not none.
    pub profile_digest: Option<Digest>,
    /// The host's launch profile the evidence was gathered under.
    pub launch_profile_id: Option<LaunchProfileId>,
    /// The execution profile the probe ran under.
    pub worker_profile: Option<WorkerProfile>,
    /// The binding the evidence was gathered through.
    pub binding_id: Option<BrokerBindingId>,
    /// The binding revision it was gathered at.
    pub binding_revision: Option<u64>,
    // The two members below are the broker's, carried as the broker's record carries them: no
    // writer sets either, and a record that holds one keeps it through every view.
    /// The desktop session generation the evidence is bound to, as the broker's record names it.
    pub desktop_generation: Option<U64>,
    /// Whether the operating-system permission the capability needs was held.
    pub os_permission_held: Option<bool>,
}

/// What a person is told when a capability is not usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Plain text, as the catalogue, the broker and the SDK carry it.
    Plain(String),
    /// A sentence the host composed from its own words, as the desktop carries it.
    Composed(Sentence),
}

/// One capability record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The versioned capability this record is about.
    pub capability_id: CapabilityId,
    /// The capability version.
    pub capability_version: Version,
    /// What the record is about.
    pub subject: Subject,
    /// The current revision of this record. Every action rechecks it.
    pub revision: CapabilityRevision,
    /// The current state.
    pub state: State,
    /// Where the record came from.
    pub source: Source,
    /// The exact identity the evidence was gathered against.
    pub identity: Identity,
    /// What makes it stale, in the order it is written.
    pub invalidated_by: Vec<Trigger>,
    /// The reason, required whenever the state is not usable.
    pub disabled_reason: Option<Reason>,
    /// When the record was gathered.
    pub observed_at: TimestampMs,
}

/// One rule a record must satisfy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// A source that cannot establish a working capability claimed one.
    UnqualifiedSource,
    /// A source that cannot establish a qualified version claimed one.
    DeclaredQualification,
    /// The record names nothing that would make it stale.
    NoInvalidation,
    /// A record from a signed profile does not name that profile.
    MissingProfileIdentity,
    /// An unusable state carries no reason.
    MissingReason,
}

impl Rule {
    /// Every rule, in the order [`Record::violations`] reports them.
    pub const ALL: [Self; 5] = [
        Self::UnqualifiedSource,
        Self::DeclaredQualification,
        Self::NoInvalidation,
        Self::MissingProfileIdentity,
        Self::MissingReason,
    ];
}

/// A record that breaks one of the rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    /// A source that cannot establish a working capability claimed one.
    #[error(
        "{evidence_source} evidence cannot establish that a capability is qualified on this host"
    )]
    UnqualifiedSource {
        /// The source that overreached.
        evidence_source: Source,
    },
    /// A source that cannot establish a qualified version claimed one.
    #[error("a package declaration cannot establish that a capability version was qualified")]
    DeclaredQualification,
    /// The record named nothing that would make it stale.
    #[error("a capability record must name at least one change that invalidates it")]
    NoInvalidation,
    /// A record from a signed profile did not name the profile it came from.
    #[error("a record from a signed profile must name that profile's digest")]
    MissingProfileIdentity,
    /// An unusable state carried no reason.
    #[error("state {state} needs a user-facing disabled reason")]
    MissingReason {
        /// The state that carried none.
        state: State,
    },
}

impl Record {
    /// Returns the violation of one rule, where the record breaks it.
    #[must_use]
    pub fn breaks(&self, rule: Rule) -> Option<Violation> {
        let broken = match rule {
            Rule::UnqualifiedSource => {
                self.state.is_usable() && !self.source.can_establish_qualified()
            }
            Rule::DeclaredQualification => {
                self.state == State::VersionQualified
                    && !self.source.can_establish_version_qualified()
            }
            Rule::NoInvalidation => self.invalidated_by.is_empty(),
            // A record from a signed profile came from that profile, whatever it says. Without the
            // profile's digest the `profile_changed` trigger has nothing to compare against, so the
            // record never goes stale.
            Rule::MissingProfileIdentity => {
                (self.source == Source::SignedRecord
                    || self.invalidated_by.contains(&Trigger::ProfileChanged))
                    && self
                        .identity
                        .profile_digest
                        .as_ref()
                        .is_none_or(Digest::is_blank)
            }
            Rule::MissingReason => !self.state.is_usable() && self.disabled_reason.is_none(),
        };
        broken.then_some(match rule {
            Rule::UnqualifiedSource => Violation::UnqualifiedSource {
                evidence_source: self.source,
            },
            Rule::DeclaredQualification => Violation::DeclaredQualification,
            Rule::NoInvalidation => Violation::NoInvalidation,
            Rule::MissingProfileIdentity => Violation::MissingProfileIdentity,
            Rule::MissingReason => Violation::MissingReason { state: self.state },
        })
    }

    /// Returns every rule the record breaks, in the order of [`Rule::ALL`].
    #[must_use]
    pub fn violations(&self) -> Vec<Violation> {
        Rule::ALL
            .into_iter()
            .filter_map(|rule| self.breaks(rule))
            .collect()
    }

    /// Returns the first rule of `order` that the record breaks. Each view names its own order,
    /// because the views have always reported the first broken rule in different orders.
    #[must_use]
    pub fn first_violation(&self, order: &[Rule]) -> Option<Violation> {
        order.iter().find_map(|rule| self.breaks(*rule))
    }
}

/// The four shapes that carry a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The catalogue's `plugin.capabilities` evidence.
    Catalogue,
    /// The broker's per-installation record.
    Broker,
    /// The desktop's record.
    Desktop,
    /// The SDK's evidence.
    Sdk,
}

impl fmt::Display for View {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Catalogue => "catalogue",
            Self::Broker => "broker",
            Self::Desktop => "desktop",
            Self::Sdk => "SDK",
        })
    }
}

/// A record a view cannot carry, or a view a record cannot be read from.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ViewError {
    /// The view has no name for the state.
    #[error("the {view} shape has no name for the state {state}")]
    State {
        /// The refusing shape.
        view: View,
        /// The state it cannot name.
        state: State,
    },
    /// The view has no name for the source.
    #[error("the {view} shape has no name for the source {evidence_source}")]
    Source {
        /// The refusing shape.
        view: View,
        /// The source it cannot name.
        evidence_source: Source,
    },
    /// The view has no name for the trigger.
    #[error("the {view} shape has no name for the trigger {trigger}")]
    Trigger {
        /// The refusing shape.
        view: View,
        /// The trigger it cannot name.
        trigger: Trigger,
    },
    /// The shape needs an environment and the record names none.
    #[error("the {view} shape needs the environment the record is about")]
    NoEnvironment {
        /// The refusing shape.
        view: View,
    },
    /// The broker's shape needs an application instance and the record names none.
    #[error("the broker shape needs the application instance the record is about")]
    NoApplicationInstance,
    /// The shape carries a version as text and the record's is a number.
    #[error("the {view} shape carries a version as text, and this record's is a number")]
    NumberVersion {
        /// The refusing shape.
        view: View,
    },
    /// The desktop's shape carries a version as a number and the record's is text.
    #[error("the desktop shape carries a version as a number, and this record's is text")]
    TextVersion,
    /// The SDK's shape needs a semantic version.
    #[error("the SDK shape needs a semantic version, and {text:?} is not one")]
    NotSemver {
        /// The text that is not one.
        text: String,
    },
    /// The desktop's shape carries a reason only as a composed sentence.
    #[error("the desktop shape carries a reason only as a composed sentence")]
    PlainReason,
    /// The shape carries a reason only as plain text.
    #[error("the {view} shape carries a reason only as plain text")]
    ComposedReason {
        /// The refusing shape.
        view: View,
    },
    /// A member of the shape refuses the text the record holds for it.
    #[error("the {view} shape refuses {text:?} as its {member}")]
    Invalid {
        /// The refusing shape.
        view: View,
        /// The member that refused it.
        member: &'static str,
        /// The text it refused.
        text: String,
    },
}

/// Returns a digest as lower-case hexadecimal text, the form the catalogue's shape writes.
fn digest_hex(digest: &Digest256) -> String {
    digest
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a lower-case hexadecimal digest, where the catalogue's shape writes one.
fn digest_from_hex(text: &str) -> Option<Digest256> {
    let bytes = text.as_bytes();
    if bytes.len() != Digest256::LEN * 2 {
        return None;
    }
    let nibble = |digit: u8| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; Digest256::LEN];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *slot = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(Digest256::from_bytes(out))
}

/// One vocabulary in both directions: every value of the view has a name in the table, and a name
/// of the table that the view lacks reads as `None`.
macro_rules! vocabulary {
    ($of_view:ident, $to_view:ident, $record:ty, $view:ty, { $($r:ident <=> $v:ident),+ $(,)? }) => {
        const fn $of_view(view: $view) -> $record {
            match view {
                $(<$view>::$v => <$record>::$r,)+
            }
        }

        #[allow(unreachable_patterns)]
        const fn $to_view(record: $record) -> Option<$view> {
            match record {
                $(<$record>::$r => Some(<$view>::$v),)+
                _ => None,
            }
        }
    };
}

vocabulary!(of_catalogue_state, catalogue_state, State, PluginCapabilityState, {
    QualifiedAvailable <=> QualifiedAvailable,
    VersionQualified <=> VersionQualified,
    MissingInstallation <=> MissingInstallation,
    PermissionRequired <=> PermissionRequired,
    Incompatible <=> Incompatible,
    TemporarilyUnavailable <=> TemporarilyUnavailable,
    NotTested <=> NotTested,
});
vocabulary!(of_catalogue_source, catalogue_source, Source, PluginEvidenceSource, {
    HostProbe <=> HostProbe,
    LiveBinding <=> LiveBinding,
    SignedRecord <=> SignedRecord,
    PackageDeclaration <=> PackageDeclaration,
});
vocabulary!(of_catalogue_trigger, catalogue_trigger, Trigger, PluginInvalidationTrigger, {
    BinaryChanged <=> BinaryChanged,
    BindingChanged <=> BindingChanged,
    SchemaChanged <=> SchemaChanged,
    OsPermissionChanged <=> OsPermissionChanged,
    DesktopGenerationChanged <=> DesktopGenerationChanged,
    ProfileChanged <=> ProfileChanged,
});
vocabulary!(of_broker_state, broker_state, State, InstanceCapabilityState, {
    QualifiedAvailable <=> QualifiedAvailable,
    VersionQualified <=> VersionQualified,
    MissingInstallation <=> MissingInstallation,
    PermissionRequired <=> PermissionRequired,
    Incompatible <=> Incompatible,
    TemporarilyUnavailable <=> TemporarilyUnavailable,
    NotTested <=> NotTested,
});
vocabulary!(of_broker_source, broker_source, Source, InstanceEvidenceSource, {
    HostProbe <=> HostProbe,
    LiveBinding <=> LiveBinding,
    SignedRecord <=> SignedRecord,
    PackageDeclaration <=> PackageDeclaration,
});
vocabulary!(of_broker_trigger, broker_trigger, Trigger, InstanceInvalidation, {
    BinaryChanged <=> BinaryChanged,
    BindingChanged <=> BindingChanged,
});
vocabulary!(of_desktop_state, desktop_state, State, CapabilityState, {
    QualifiedAvailable <=> QualifiedAvailable,
    MissingInstallation <=> MissingInstallation,
    PermissionRequired <=> PermissionRequired,
    Incompatible <=> Incompatible,
    TemporarilyUnavailable <=> TemporarilyUnavailable,
    NotTested <=> NotTested,
});
vocabulary!(of_desktop_source, desktop_source, Source, CapabilityEvidenceSource, {
    HostProbe <=> DisclosedProbe,
    PlatformQuery <=> PlatformQuery,
    SignedRecord <=> SignedCompatibilityRecord,
    NotProbed <=> NotProbed,
});
vocabulary!(of_desktop_trigger, desktop_trigger, Trigger, CapabilityInvalidation, {
    BinaryChanged <=> BinaryIdentity,
    BindingChanged <=> BindingIdentity,
    SchemaChanged <=> PackageSchema,
    OsPermissionChanged <=> OsPermission,
    DesktopGenerationChanged <=> DesktopGeneration,
    WorkerProfile <=> WorkerProfile,
});

/// The triggers of a record in one view's words, or the first the view cannot name.
fn triggers_in<V>(
    record: &Record,
    view: View,
    name: impl Fn(Trigger) -> Option<V>,
) -> Result<Vec<V>, ViewError> {
    record
        .invalidated_by
        .iter()
        .map(|trigger| {
            name(*trigger).ok_or(ViewError::Trigger {
                view,
                trigger: *trigger,
            })
        })
        .collect()
}

fn state_in<V>(record: &Record, view: View, name: fn(State) -> Option<V>) -> Result<V, ViewError> {
    name(record.state).ok_or(ViewError::State {
        view,
        state: record.state,
    })
}

fn source_in<V>(
    record: &Record,
    view: View,
    name: fn(Source) -> Option<V>,
) -> Result<V, ViewError> {
    name(record.source).ok_or(ViewError::Source {
        view,
        evidence_source: record.source,
    })
}

/// The plain reason of a record, for a shape that carries one.
fn plain_reason(record: &Record, view: View) -> Result<Option<&str>, ViewError> {
    match &record.disabled_reason {
        None => Ok(None),
        Some(Reason::Plain(text)) => Ok(Some(text)),
        Some(Reason::Composed(_)) => Err(ViewError::ComposedReason { view }),
    }
}

/// The version text of a record, for a shape that carries one.
fn text_version(record: &Record, view: View) -> Result<&str, ViewError> {
    match &record.capability_version {
        Version::Text(text) => Ok(text),
        Version::Number(_) => Err(ViewError::NumberVersion { view }),
    }
}

/// The 32 bytes of a digest, for a shape that carries only those.
fn digest_bytes(
    view: View,
    member: &'static str,
    digest: Option<&Digest>,
) -> Result<Option<Digest256>, ViewError> {
    digest
        .map(|digest| {
            digest
                .bytes()
                .ok_or_else(|| invalid(view, member, &digest.to_text()))
        })
        .transpose()
}

fn invalid(view: View, member: &'static str, text: &str) -> ViewError {
    ViewError::Invalid {
        view,
        member,
        text: text.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// The catalogue's shape
// ---------------------------------------------------------------------------------------------

impl TryFrom<&PluginCapabilityEvidence> for Record {
    type Error = ViewError;

    fn try_from(view: &PluginCapabilityEvidence) -> Result<Self, ViewError> {
        Ok(Self {
            capability_id: view.capability.clone(),
            capability_version: Version::Text(view.capability_version.clone()),
            subject: Subject {
                environment_id: Some(view.subject.environment_id),
                application: view.subject.application.0.clone(),
                terminal: view.subject.terminal.0.clone(),
                desktop_generation: view.subject.desktop_generation.0.clone(),
                ..Subject::default()
            },
            revision: view.revision,
            state: of_catalogue_state(view.state),
            source: of_catalogue_source(view.source),
            identity: Identity {
                // The shape writes no package digest as the empty text, and no profile digest as null.
                package_digest: (!view.package_digest.is_empty())
                    .then(|| Digest::from_text(&view.package_digest)),
                profile_digest: view.profile_digest.0.as_deref().map(Digest::from_text),
                ..Identity::default()
            },
            invalidated_by: view
                .invalidated_by
                .iter()
                .copied()
                .map(of_catalogue_trigger)
                .collect(),
            disabled_reason: view.disabled_reason.0.clone().map(Reason::Plain),
            observed_at: view.observed_at_ms,
        })
    }
}

impl TryFrom<&Record> for PluginCapabilityEvidence {
    type Error = ViewError;

    fn try_from(record: &Record) -> Result<Self, ViewError> {
        let view = View::Catalogue;
        let environment_id = record
            .subject
            .environment_id
            .ok_or(ViewError::NoEnvironment { view })?;
        let version = text_version(record, view)?;
        let reason = plain_reason(record, view)?;
        Ok(Self {
            capability: record.capability_id.clone(),
            capability_version: version.to_owned(),
            revision: record.revision,
            subject: PluginEvidenceSubject {
                environment_id,
                application: Nullable(record.subject.application.clone()),
                terminal: Nullable(record.subject.terminal.clone()),
                desktop_generation: Nullable(record.subject.desktop_generation.clone()),
            },
            state: state_in(record, view, catalogue_state)?,
            source: source_in(record, view, catalogue_source)?,
            package_digest: record
                .identity
                .package_digest
                .as_ref()
                .map(Digest::to_text)
                .unwrap_or_default(),
            profile_digest: Nullable(record.identity.profile_digest.as_ref().map(Digest::to_text)),
            invalidated_by: triggers_in(record, view, catalogue_trigger)?,
            disabled_reason: Nullable(reason.map(str::to_owned)),
            observed_at_ms: record.observed_at,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The broker's shape
// ---------------------------------------------------------------------------------------------

impl From<&InstanceCapabilityRecord> for Record {
    fn from(view: &InstanceCapabilityRecord) -> Self {
        let identity = &view.identity;
        Self {
            capability_id: view.capability_id.clone(),
            capability_version: Version::Text(view.capability_version.clone()),
            subject: Subject {
                application_instance_id: Some(view.application_instance_id),
                ..Subject::default()
            },
            revision: view.revision,
            state: of_broker_state(view.state),
            source: of_broker_source(view.source),
            identity: Identity {
                binary_digest: identity.binary_digest.0,
                schema_version: identity
                    .schema_version
                    .0
                    .as_ref()
                    .map(|text| text.0.clone()),
                plugin_id: identity
                    .plugin_id
                    .0
                    .as_ref()
                    .map(|id| id.as_str().to_owned()),
                package_digest: identity.package_digest.0.map(Digest::Bytes),
                publisher_id: identity
                    .publisher_id
                    .0
                    .as_ref()
                    .map(|id| id.as_str().to_owned()),
                profile_digest: identity.qualification_profile_digest.0.map(Digest::Bytes),
                launch_profile_id: identity.profile_id.0.clone(),
                binding_id: identity.binding_id.0,
                binding_revision: identity.binding_revision.0.map(AgentBindingRevision::get),
                desktop_generation: identity.desktop_generation.0,
                os_permission_held: identity.os_permission_held.0,
                ..Identity::default()
            },
            invalidated_by: view
                .invalidated_by
                .iter()
                .copied()
                .map(of_broker_trigger)
                .collect(),
            disabled_reason: view.disabled_reason.0.clone().map(Reason::Plain),
            observed_at: view.observed_at,
        }
    }
}

impl TryFrom<&Record> for InstanceCapabilityRecord {
    type Error = ViewError;

    fn try_from(record: &Record) -> Result<Self, ViewError> {
        let view = View::Broker;
        let application_instance_id = record
            .subject
            .application_instance_id
            .ok_or(ViewError::NoApplicationInstance)?;
        let version = text_version(record, view)?;
        let reason = plain_reason(record, view)?;
        let identity = &record.identity;
        let plugin_id = identity
            .plugin_id
            .as_deref()
            .map(|text| PluginId::new(text).map_err(|_| invalid(view, "plugin_id", text)))
            .transpose()?;
        let publisher_id = identity
            .publisher_id
            .as_deref()
            .map(|text| PublisherId::new(text).map_err(|_| invalid(view, "publisher_id", text)))
            .transpose()?;
        Ok(Self {
            capability_id: record.capability_id.clone(),
            capability_version: version.to_owned(),
            application_instance_id,
            identity: InstanceCapabilityIdentity {
                binary_digest: Nullable(identity.binary_digest),
                schema_version: Nullable(
                    identity.schema_version.clone().map(MethodTableVersionText),
                ),
                plugin_id: Nullable(plugin_id),
                package_digest: Nullable(digest_bytes(
                    view,
                    "package_digest",
                    identity.package_digest.as_ref(),
                )?),
                publisher_id: Nullable(publisher_id),
                qualification_profile_digest: Nullable(digest_bytes(
                    view,
                    "profile_digest",
                    identity.profile_digest.as_ref(),
                )?),
                profile_id: Nullable(identity.launch_profile_id.clone()),
                binding_id: Nullable(identity.binding_id),
                binding_revision: Nullable(
                    identity.binding_revision.map(AgentBindingRevision::new),
                ),
                desktop_generation: Nullable(identity.desktop_generation),
                os_permission_held: Nullable(identity.os_permission_held),
            },
            revision: record.revision,
            state: state_in(record, view, broker_state)?,
            source: source_in(record, view, broker_source)?,
            invalidated_by: triggers_in(record, view, broker_trigger)?
                .into_iter()
                .collect(),
            disabled_reason: Nullable(reason.map(str::to_owned)),
            observed_at: record.observed_at,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The desktop's shape
// ---------------------------------------------------------------------------------------------

impl From<&CapabilityRecord> for Record {
    fn from(view: &CapabilityRecord) -> Self {
        let identity = &view.identity;
        Self {
            capability_id: view.capability.clone(),
            capability_version: Version::Number(view.version.get()),
            subject: Subject {
                environment_id: Some(view.subject.environment_id),
                application: view.subject.application.0.clone(),
                terminal: view.subject.terminal.0.clone(),
                desktop_session_id: view.subject.desktop_session_id.0.clone(),
                session_id: view.subject.session_id.0,
                ..Subject::default()
            },
            revision: view.revision,
            state: of_desktop_state(view.state),
            source: of_desktop_source(view.evidence_source),
            identity: Identity {
                binary: identity.binary.0.clone(),
                binary_version: identity.version.0.clone(),
                plugin_id: identity.package.0.clone(),
                schema_version: identity.schema.0.clone(),
                worker_profile: identity.profile.0,
                ..Identity::default()
            },
            invalidated_by: view
                .invalidation
                .iter()
                .copied()
                .map(of_desktop_trigger)
                .collect(),
            disabled_reason: view.disabled_reason.0.clone().map(Reason::Composed),
            observed_at: view.observed_at_ms,
        }
    }
}

impl TryFrom<&Record> for CapabilityRecord {
    type Error = ViewError;

    fn try_from(record: &Record) -> Result<Self, ViewError> {
        let view = View::Desktop;
        let environment_id = record
            .subject
            .environment_id
            .ok_or(ViewError::NoEnvironment { view })?;
        let Version::Number(version) = record.capability_version else {
            return Err(ViewError::TextVersion);
        };
        let reason = match &record.disabled_reason {
            None => None,
            Some(Reason::Composed(sentence)) => Some(sentence.clone()),
            Some(Reason::Plain(_)) => return Err(ViewError::PlainReason),
        };
        let identity = &record.identity;
        Ok(Self {
            capability: record.capability_id.clone(),
            version: U64::new(version),
            subject: CapabilitySubject {
                environment_id,
                desktop_session_id: Nullable(record.subject.desktop_session_id.clone()),
                session_id: Nullable(record.subject.session_id),
                application: Nullable(record.subject.application.clone()),
                terminal: Nullable(record.subject.terminal.clone()),
            },
            revision: record.revision,
            state: state_in(record, view, desktop_state)?,
            evidence_source: source_in(record, view, desktop_source)?,
            identity: CapabilityIdentity {
                binary: Nullable(identity.binary.clone()),
                version: Nullable(identity.binary_version.clone()),
                package: Nullable(identity.plugin_id.clone()),
                schema: Nullable(identity.schema_version.clone()),
                profile: Nullable(identity.worker_profile),
            },
            invalidation: triggers_in(record, view, desktop_trigger)?,
            disabled_reason: Nullable(reason),
            observed_at_ms: record.observed_at,
        })
    }
}
