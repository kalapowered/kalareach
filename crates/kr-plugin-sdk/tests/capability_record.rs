//! The SDK's capability evidence as a view of the one capability record.
//!
//! The evidence converts into the record and the record converts back into it, or is refused by
//! name where the SDK's types are narrower: a semantic version, a label, a one-line reason, four
//! sources and six triggers. The evidence reports the first rule it breaks in its own order, and
//! the record's projection into the catalogue's wire shape is what the catalogue has always
//! written.

use kr_plugin_sdk::capability::{
    CapabilityEvidence, CapabilityState, EvidenceError, EvidenceSource, EvidenceSubject,
    InvalidationTrigger, SubjectIdentity,
};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::{PluginId, PublisherId};
use kr_plugin_sdk::text::{DisabledReason, Label};
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::capability::{
    Digest, Identity, Reason, Record, Source, State, Trigger, Version, View, ViewError,
};
use kr_protocol::catalogue::{
    PluginCapabilityEvidence, PluginCapabilityState, PluginEvidenceSource, PluginEvidenceSubject,
    PluginInvalidationTrigger,
};
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::ids::{CapabilityId, CapabilityRevision, EnvironmentId};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, Uuid};

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes([1; 16]))
}

fn label(text: &str) -> Label {
    Label::new(text).expect("a label")
}

fn evidence() -> CapabilityEvidence {
    CapabilityEvidence {
        capability_id: CapabilityId::new("plugin.terminal.stream/1").expect("a capability"),
        capability_version: PackageVersion::parse("1.2.0").expect("a version"),
        subject: EvidenceSubject {
            environment_id: environment(),
            application: Nullable::null(),
            terminal: Nullable::null(),
            desktop_generation: Nullable::null(),
        },
        identity: SubjectIdentity {
            binary_digest: Nullable::null(),
            schema_version: Nullable::null(),
            plugin_id: Nullable::null(),
            package_digest: Nullable::null(),
            publisher_id: Nullable::null(),
            profile_digest: Nullable::null(),
            binding_revision: Nullable::null(),
        },
        revision: CapabilityRevision::new(3),
        state: CapabilityState::NotTested,
        source: EvidenceSource::PackageDeclaration,
        invalidated_by: CanonicalSet::from_iter([InvalidationTrigger::BinaryChanged]),
        disabled_reason: Nullable::some(DisabledReason::new("not checked yet").expect("a reason")),
        observed_at: TimestampMs::new(1_760_000_000_000),
    }
}

fn populated() -> CapabilityEvidence {
    let mut populated = evidence();
    populated.subject.application = Nullable::some(label("Codex"));
    populated.subject.terminal = Nullable::some(label("xterm"));
    populated.subject.desktop_generation = Nullable::some(label("generation-4"));
    populated.identity = SubjectIdentity {
        binary_digest: Nullable::some(PayloadDigest::of(b"binary")),
        schema_version: Nullable::some(PackageVersion::parse("2.1.278").expect("a version")),
        plugin_id: Nullable::some(PluginId::new("kalareach.codex-bridge").expect("a plugin")),
        package_digest: Nullable::some(PayloadDigest::of(b"package")),
        publisher_id: Nullable::some(PublisherId::new("kalareach").expect("a publisher")),
        profile_digest: Nullable::some(PayloadDigest::of(b"profile")),
        binding_revision: Nullable::some(CapabilityRevision::new(8)),
    };
    populated.state = CapabilityState::VersionQualified;
    populated.source = EvidenceSource::SignedRecord;
    populated.invalidated_by = CanonicalSet::from_iter([
        InvalidationTrigger::ProfileChanged,
        InvalidationTrigger::BindingChanged,
        InvalidationTrigger::SchemaChanged,
    ]);
    populated
}

fn digest_of(bytes: &[u8]) -> Digest256 {
    Digest256::from_bytes(*PayloadDigest::of(bytes).as_bytes())
}

#[test]
fn the_sdk_view_reads_to_the_record_and_back() {
    let view = populated();
    let record = Record::from(&view);
    assert_eq!(record.capability_id, view.capability_id);
    assert_eq!(record.capability_version, Version::Text("1.2.0".to_owned()));
    assert_eq!(record.subject.environment_id, Some(environment()));
    assert_eq!(record.subject.application.as_deref(), Some("Codex"));
    assert_eq!(record.subject.terminal.as_deref(), Some("xterm"));
    assert_eq!(
        record.subject.desktop_generation.as_deref(),
        Some("generation-4")
    );
    assert_eq!(record.revision, CapabilityRevision::new(3));
    assert_eq!(record.state, State::VersionQualified);
    assert_eq!(record.source, Source::SignedRecord);
    assert_eq!(record.identity.binary_digest, Some(digest_of(b"binary")));
    assert_eq!(record.identity.schema_version.as_deref(), Some("2.1.278"));
    assert_eq!(
        record.identity.plugin_id.as_deref(),
        Some("kalareach.codex-bridge")
    );
    assert_eq!(
        record.identity.package_digest,
        Some(Digest::Bytes(digest_of(b"package")))
    );
    assert_eq!(record.identity.publisher_id.as_deref(), Some("kalareach"));
    assert_eq!(
        record.identity.profile_digest,
        Some(Digest::Bytes(digest_of(b"profile")))
    );
    // The binding revision is the identity's: a record from the SDK carries it and a view of it
    // returns it.
    assert_eq!(record.identity.binding_revision, Some(8));
    // The set reads in ascending order.
    assert_eq!(
        record.invalidated_by,
        vec![
            Trigger::BindingChanged,
            Trigger::SchemaChanged,
            Trigger::ProfileChanged
        ]
    );
    assert_eq!(
        record.disabled_reason,
        Some(Reason::Plain("not checked yet".to_owned()))
    );
    assert_eq!(record.observed_at, TimestampMs::new(1_760_000_000_000));
    assert_eq!(
        CapabilityEvidence::try_from(&record).expect("the record writes"),
        view
    );

    // Nothing named comes back as nothing named.
    let bare = evidence();
    let record = Record::from(&bare);
    assert_eq!(record.identity, Identity::default());
    assert_eq!(
        CapabilityEvidence::try_from(&record).expect("the record writes"),
        bare
    );
    // A usable state needs no reason, and a record from a host probe is the SDK's own.
    let mut usable = evidence();
    usable.state = CapabilityState::QualifiedAvailable;
    usable.source = EvidenceSource::HostProbe;
    usable.disabled_reason = Nullable::null();
    assert_eq!(
        CapabilityEvidence::try_from(&Record::from(&usable)).expect("the record writes"),
        usable
    );
}

#[test]
fn the_sdk_view_refuses_what_it_cannot_carry() {
    let record = Record::from(&evidence());

    let mut refused = record.clone();
    refused.subject.environment_id = None;
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(ViewError::NoEnvironment { view: View::Sdk })
    );
    let mut refused = record.clone();
    refused.capability_version = Version::Number(1);
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(ViewError::NumberVersion { view: View::Sdk })
    );
    let mut refused = record.clone();
    refused.capability_version = Version::Text("one".to_owned());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(ViewError::NotSemver {
            text: "one".to_owned()
        })
    );
    let mut refused = record.clone();
    refused.disabled_reason = Some(Reason::Composed(Sentence::new().stated("a sentence")));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(ViewError::ComposedReason { view: View::Sdk })
    );
    // The SDK has no name for the desktop's two other sources, or for the worker profile trigger.
    for evidence_source in [Source::PlatformQuery, Source::NotProbed] {
        let mut refused = record.clone();
        refused.source = evidence_source;
        assert_eq!(
            CapabilityEvidence::try_from(&refused),
            Err(ViewError::Source {
                view: View::Sdk,
                evidence_source
            })
        );
    }
    let mut refused = record.clone();
    refused.invalidated_by = vec![Trigger::BinaryChanged, Trigger::WorkerProfile];
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(ViewError::Trigger {
            view: View::Sdk,
            trigger: Trigger::WorkerProfile
        })
    );
    // A text its typed members refuse: a reason over its bound or on two lines, an empty label, an
    // identifier the id type refuses.
    let invalid = |member: &'static str, text: &str| ViewError::Invalid {
        view: View::Sdk,
        member,
        text: text.to_owned(),
    };
    let long = "x".repeat(DisabledReason::LIMIT + 1);
    let mut refused = record.clone();
    refused.disabled_reason = Some(Reason::Plain(long.clone()));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("disabled_reason", &long))
    );
    let mut refused = record.clone();
    refused.disabled_reason = Some(Reason::Plain("two\nlines".to_owned()));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("disabled_reason", "two\nlines"))
    );
    let mut refused = record.clone();
    refused.subject.application = Some(String::new());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("application", ""))
    );
    let mut refused = record.clone();
    refused.subject.terminal = Some("x".repeat(Label::LIMIT + 1));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("terminal", &"x".repeat(Label::LIMIT + 1)))
    );
    let mut refused = record.clone();
    refused.identity.plugin_id = Some(String::new());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("plugin_id", ""))
    );
    let mut refused = record.clone();
    refused.identity.publisher_id = Some("Not A Slug".to_owned());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("publisher_id", "Not A Slug"))
    );
    let mut refused = record.clone();
    refused.subject.desktop_generation = Some(String::new());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("desktop_generation", ""))
    );
    let mut refused = record.clone();
    refused.identity.schema_version = Some("latest".to_owned());
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("schema_version", "latest"))
    );
    // A digest the SDK's 32 bytes cannot hold: the catalogue's text is refused, by member.
    let mut refused = record.clone();
    refused.identity.package_digest = Some(Digest::Text("sha256:ab".to_owned()));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("package_digest", "sha256:ab"))
    );
    let mut refused = record;
    refused.identity.profile_digest = Some(Digest::Text(String::new()));
    assert_eq!(
        CapabilityEvidence::try_from(&refused),
        Err(invalid("profile_digest", ""))
    );
}

/// The SDK's whole conversion table, each pair written out: every state, source and trigger the SDK
/// names reads as the record's value, and the record's value writes back as the SDK's.
#[test]
fn the_sdk_view_converts_each_state_source_and_trigger_both_ways() {
    let states = [
        (
            CapabilityState::QualifiedAvailable,
            State::QualifiedAvailable,
        ),
        (CapabilityState::VersionQualified, State::VersionQualified),
        (
            CapabilityState::MissingInstallation,
            State::MissingInstallation,
        ),
        (
            CapabilityState::PermissionRequired,
            State::PermissionRequired,
        ),
        (CapabilityState::Incompatible, State::Incompatible),
        (
            CapabilityState::TemporarilyUnavailable,
            State::TemporarilyUnavailable,
        ),
        (CapabilityState::NotTested, State::NotTested),
    ];
    for (view, record) in states {
        let mut read = evidence();
        read.state = view;
        assert_eq!(
            Record::from(&read).state,
            record,
            "{view:?} reads as {record:?}"
        );
        let mut written = Record::from(&evidence());
        written.state = record;
        assert_eq!(
            CapabilityEvidence::try_from(&written).map(|written| written.state),
            Ok(view),
            "{record:?} writes as {view:?}"
        );
    }

    let sources = [
        (EvidenceSource::HostProbe, Source::HostProbe),
        (EvidenceSource::LiveBinding, Source::LiveBinding),
        (EvidenceSource::SignedRecord, Source::SignedRecord),
        (
            EvidenceSource::PackageDeclaration,
            Source::PackageDeclaration,
        ),
    ];
    for (view, record) in sources {
        let mut read = evidence();
        read.source = view;
        assert_eq!(
            Record::from(&read).source,
            record,
            "{view:?} reads as {record:?}"
        );
        let mut written = Record::from(&evidence());
        written.source = record;
        assert_eq!(
            CapabilityEvidence::try_from(&written).map(|written| written.source),
            Ok(view),
            "{record:?} writes as {view:?}"
        );
    }

    // The SDK's two questions about its sources answer as the record's do.
    for (source, qualified, version_qualified) in [
        (EvidenceSource::HostProbe, true, true),
        (EvidenceSource::LiveBinding, true, true),
        (EvidenceSource::SignedRecord, false, true),
        (EvidenceSource::PackageDeclaration, false, false),
    ] {
        assert_eq!(source.can_establish_qualified(), qualified, "{source:?}");
        assert_eq!(
            source.can_establish_version_qualified(),
            version_qualified,
            "{source:?}"
        );
    }

    let triggers = [
        (InvalidationTrigger::BinaryChanged, Trigger::BinaryChanged),
        (InvalidationTrigger::BindingChanged, Trigger::BindingChanged),
        (InvalidationTrigger::SchemaChanged, Trigger::SchemaChanged),
        (
            InvalidationTrigger::OsPermissionChanged,
            Trigger::OsPermissionChanged,
        ),
        (
            InvalidationTrigger::DesktopGenerationChanged,
            Trigger::DesktopGenerationChanged,
        ),
        (InvalidationTrigger::ProfileChanged, Trigger::ProfileChanged),
    ];
    for (view, record) in triggers {
        let mut read = evidence();
        read.invalidated_by = CanonicalSet::from_iter([view]);
        assert_eq!(
            Record::from(&read).invalidated_by,
            vec![record],
            "{view:?} reads as {record:?}"
        );
        let mut written = Record::from(&evidence());
        written.invalidated_by = vec![record];
        assert_eq!(
            CapabilityEvidence::try_from(&written).map(|written| written.invalidated_by),
            Ok(CanonicalSet::from_iter([view])),
            "{record:?} writes as {view:?}"
        );
    }
}

/// Records that break two rules or more, and the first the SDK reports.
#[test]
fn the_sdk_validate_reports_the_first_broken_rule_in_its_own_order() {
    let mut cases: Vec<(&str, CapabilityEvidence, EvidenceError)> = Vec::new();

    // A signed record that claims a usable state, names nothing that would make it stale and
    // names no profile: the profile comes first here, where the broker reports the source first.
    let mut record = evidence();
    record.state = CapabilityState::QualifiedAvailable;
    record.source = EvidenceSource::SignedRecord;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "the profile before the overreach",
        record,
        EvidenceError::MissingProfileIdentity,
    ));

    let mut record = evidence();
    record.state = CapabilityState::VersionQualified;
    record.invalidated_by = CanonicalSet::new();
    cases.push((
        "declaration before no trigger",
        record,
        EvidenceError::DeclaredQualification,
    ));

    // A package declaration that claims a qualified version and names the profile trigger with no
    // profile digest: the declaration comes first.
    let mut record = evidence();
    record.state = CapabilityState::VersionQualified;
    record.invalidated_by = CanonicalSet::from_iter([InvalidationTrigger::ProfileChanged]);
    cases.push((
        "declaration before the profile",
        record,
        EvidenceError::DeclaredQualification,
    ));

    // A signed version with no trigger, no profile and no reason: the profile comes first.
    let mut record = evidence();
    record.state = CapabilityState::VersionQualified;
    record.source = EvidenceSource::SignedRecord;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "the profile before the reason and the trigger",
        record,
        EvidenceError::MissingProfileIdentity,
    ));

    // No reason and no trigger from a probe: the reason comes first, where the broker reports no
    // trigger first.
    let mut record = evidence();
    record.source = EvidenceSource::HostProbe;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "the reason before no trigger",
        record,
        EvidenceError::MissingDisabledReason {
            state: CapabilityState::NotTested,
        },
    ));

    // A profile trigger from a probe with no profile digest.
    let mut record = evidence();
    record.source = EvidenceSource::HostProbe;
    record.invalidated_by = CanonicalSet::from_iter([InvalidationTrigger::ProfileChanged]);
    cases.push((
        "a profile trigger without a profile",
        record,
        EvidenceError::MissingProfileIdentity,
    ));

    // A usable state from the two sources that cannot establish it, each by its own name.
    for (source, source_name) in [
        (EvidenceSource::SignedRecord, "signed catalogue"),
        (EvidenceSource::PackageDeclaration, "package declaration"),
    ] {
        let mut record = evidence();
        record.state = CapabilityState::QualifiedAvailable;
        record.source = source;
        record.identity.profile_digest = Nullable::some(PayloadDigest::of(b"profile"));
        record.disabled_reason = Nullable::null();
        cases.push((
            "an overreach",
            record,
            EvidenceError::UnqualifiedSource { source_name },
        ));
    }

    let mut record = evidence();
    record.invalidated_by = CanonicalSet::new();
    cases.push((
        "no trigger alone",
        record,
        EvidenceError::NoInvalidationTrigger,
    ));

    // A usable state from a package declaration with no trigger: the overreach comes before the
    // missing trigger. A usable state needs no reason.
    let mut record = evidence();
    record.state = CapabilityState::QualifiedAvailable;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "the overreach before no trigger",
        record,
        EvidenceError::UnqualifiedSource {
            source_name: "package declaration",
        },
    ));

    for (name, record, expected) in cases {
        assert_eq!(record.validate(), Err(expected), "{name}");
    }
    assert_eq!(evidence().validate(), Ok(()));
    assert_eq!(populated().validate(), Ok(()));
}

#[test]
fn the_sdk_projection_into_the_catalogue_wire_keeps_what_the_catalogue_names() {
    // The catalogue's shape names the environment, application, terminal and generation, the
    // package and profile digests, and the reason. It has no binary digest, schema version, plugin,
    // publisher or binding, and it writes no package digest as the empty text.
    let projected =
        PluginCapabilityEvidence::try_from(&Record::from(&populated())).expect("the view writes");
    assert_eq!(
        projected,
        PluginCapabilityEvidence {
            capability: CapabilityId::new("plugin.terminal.stream/1").expect("a capability"),
            capability_version: "1.2.0".to_owned(),
            revision: CapabilityRevision::new(3),
            subject: PluginEvidenceSubject {
                environment_id: environment(),
                application: Nullable::some("Codex".to_owned()),
                terminal: Nullable::some("xterm".to_owned()),
                desktop_generation: Nullable::some("generation-4".to_owned()),
            },
            state: PluginCapabilityState::VersionQualified,
            source: PluginEvidenceSource::SignedRecord,
            package_digest: PayloadDigest::of(b"package").to_string(),
            profile_digest: Nullable::some(PayloadDigest::of(b"profile").to_string()),
            invalidated_by: vec![
                PluginInvalidationTrigger::BindingChanged,
                PluginInvalidationTrigger::SchemaChanged,
                PluginInvalidationTrigger::ProfileChanged,
            ],
            disabled_reason: Nullable::some("not checked yet".to_owned()),
            observed_at_ms: TimestampMs::new(1_760_000_000_000),
        }
    );
    let bare =
        PluginCapabilityEvidence::try_from(&Record::from(&evidence())).expect("the view writes");
    assert_eq!(bare.package_digest, "");
    assert_eq!(bare.profile_digest, Nullable::null());
}
