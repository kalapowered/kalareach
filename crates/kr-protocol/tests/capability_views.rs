//! The capability record and the catalogue, broker and desktop views of it.
//!
//! The record is one shape with one vocabulary table and one rule set. Each wire shape is a view:
//! it converts into the record, and the record converts back into it or is refused by name. These
//! cases pin the vocabulary table, the rules and the order in which the broker reports them, what
//! each view reads and writes, what each refuses and what each has no place for.

use kr_protocol::broker::{
    CapabilityError, InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation, MAX_BROKER_REASON_LEN, MethodTableVersionText,
};
use kr_protocol::capability::{
    Digest, Identity, Reason, Record, Rule, Source, State, Subject, Trigger, Version, View,
    ViewError, Violation,
};
use kr_protocol::catalogue::{
    PluginCapabilityEvidence, PluginCapabilityState, PluginEvidenceSource, PluginEvidenceSubject,
    PluginInvalidationTrigger,
};
use kr_protocol::desktop::{
    CapabilityEvidenceSource, CapabilityIdentity, CapabilityInvalidation, CapabilityRecord,
    CapabilityState, CapabilitySubject,
};
use kr_protocol::hostinfo::export::{Provenance as _, Sentence};
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{
    AgentBindingRevision, ApplicationInstanceId, BrokerBindingId, CapabilityId, CapabilityRevision,
    DesktopSessionId, EnvironmentId, LaunchProfileId, PluginId, PublisherId, SessionId,
};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64, Uuid};

fn uuid(number: u8) -> Uuid {
    Uuid::from_bytes([number; 16])
}

fn capability() -> CapabilityId {
    CapabilityId::new("plugin.terminal.stream/1").expect("a capability identifier")
}

fn digest(byte: u8) -> Digest256 {
    Digest256::from_bytes([byte; 32])
}

fn hex(byte: &str) -> String {
    byte.repeat(32)
}

fn environment() -> EnvironmentId {
    EnvironmentId::new(uuid(1))
}

/// A record inside the reach of every view but the desktop's states: not tested, declared, with a
/// reason and one trigger.
fn base() -> Record {
    Record {
        capability_id: capability(),
        capability_version: Version::Text("1.2.0".to_owned()),
        subject: Subject {
            environment_id: Some(environment()),
            ..Subject::default()
        },
        revision: CapabilityRevision::new(3),
        state: State::NotTested,
        source: Source::PackageDeclaration,
        identity: Identity::default(),
        invalidated_by: vec![Trigger::BinaryChanged],
        disabled_reason: Some(Reason::Plain("not checked yet".to_owned())),
        observed_at: TimestampMs::new(1_760_000_000_000),
    }
}

// ---------------------------------------------------------------------------------------------
// The vocabulary table
// ---------------------------------------------------------------------------------------------

#[test]
fn the_vocabulary_table_names_seven_states_six_sources_and_seven_triggers() {
    assert_eq!(
        State::ALL.map(State::as_str),
        [
            "qualified_available",
            "version_qualified",
            "missing_installation",
            "permission_required",
            "incompatible",
            "temporarily_unavailable",
            "not_tested",
        ]
    );
    assert_eq!(
        Source::ALL.map(Source::as_str),
        [
            "host_probe",
            "live_binding",
            "signed_record",
            "package_declaration",
            "platform_query",
            "not_probed",
        ]
    );
    assert_eq!(
        Trigger::ALL.map(Trigger::as_str),
        [
            "binary_changed",
            "binding_changed",
            "schema_changed",
            "os_permission_changed",
            "desktop_generation_changed",
            "profile_changed",
            "worker_profile",
        ]
    );
    // Only the qualified state is usable, and only a probe or a live binding establishes it.
    assert_eq!(
        State::ALL.map(State::is_usable),
        [true, false, false, false, false, false, false]
    );
    assert_eq!(
        Source::ALL.map(Source::can_establish_qualified),
        [true, true, false, false, false, false]
    );
    assert_eq!(
        Source::ALL.map(Source::can_establish_version_qualified),
        [true, true, true, false, false, false]
    );
    // The broker's own two questions about its four sources answer as the record's do.
    for (source, qualified, version_qualified) in [
        (InstanceEvidenceSource::HostProbe, true, true),
        (InstanceEvidenceSource::LiveBinding, true, true),
        (InstanceEvidenceSource::SignedRecord, false, true),
        (InstanceEvidenceSource::PackageDeclaration, false, false),
    ] {
        assert_eq!(source.can_establish_qualified(), qualified, "{source}");
        assert_eq!(
            source.can_establish_version_qualified(),
            version_qualified,
            "{source}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The rules and the order the broker reports them in
// ---------------------------------------------------------------------------------------------

fn digest_present(record: &mut Record) {
    record.identity.profile_digest = Some(Digest::Bytes(digest(0xcd)));
}

#[test]
fn the_rules_name_each_violation_and_report_every_one_a_record_breaks() {
    // A record that breaks nothing.
    let mut clean = base();
    assert_eq!(clean.violations(), vec![]);
    clean.state = State::QualifiedAvailable;
    clean.source = Source::HostProbe;
    clean.disabled_reason = None;
    assert_eq!(clean.violations(), vec![]);

    // A usable state from a source that cannot establish it, the signed record and the platform
    // query among them.
    for source in [Source::SignedRecord, Source::PackageDeclaration] {
        let mut record = clean.clone();
        record.source = source;
        digest_present(&mut record);
        assert_eq!(
            record.violations(),
            vec![Violation::UnqualifiedSource {
                evidence_source: source
            }],
            "{source}"
        );
    }
    let mut record = clean.clone();
    record.source = Source::PlatformQuery;
    assert_eq!(
        record.violations(),
        vec![Violation::UnqualifiedSource {
            evidence_source: Source::PlatformQuery
        }]
    );

    // A qualified version from a package declaration.
    let mut record = base();
    record.state = State::VersionQualified;
    assert_eq!(record.violations(), vec![Violation::DeclaredQualification]);
    // A signed record may establish one, with the profile it came from.
    record.source = Source::SignedRecord;
    assert_eq!(record.violations(), vec![Violation::MissingProfileIdentity]);
    digest_present(&mut record);
    assert_eq!(record.violations(), vec![]);

    // A profile trigger needs the digest to compare against, whatever the source.
    let mut record = base();
    record.source = Source::HostProbe;
    record.invalidated_by = vec![Trigger::ProfileChanged];
    assert_eq!(record.violations(), vec![Violation::MissingProfileIdentity]);
    digest_present(&mut record);
    assert_eq!(record.violations(), vec![]);
    // A digest that names nothing names no profile, and any other text does.
    record.identity.profile_digest = Some(Digest::Text(String::new()));
    assert_eq!(record.violations(), vec![Violation::MissingProfileIdentity]);
    record.identity.profile_digest = Some(Digest::Text("sha256:ab".to_owned()));
    assert_eq!(record.violations(), vec![]);

    // Nothing that makes it stale, and an unusable state with no reason.
    let mut record = base();
    record.invalidated_by = vec![];
    assert_eq!(record.violations(), vec![Violation::NoInvalidation]);
    let mut record = base();
    record.disabled_reason = None;
    assert_eq!(
        record.violations(),
        vec![Violation::MissingReason {
            state: State::NotTested
        }]
    );

    // Three broken rules: all three, in the order of the table, and the first of any order.
    let mut record = base();
    record.state = State::QualifiedAvailable;
    record.source = Source::SignedRecord;
    record.invalidated_by = vec![];
    assert_eq!(
        record.violations(),
        vec![
            Violation::UnqualifiedSource {
                evidence_source: Source::SignedRecord
            },
            Violation::NoInvalidation,
            Violation::MissingProfileIdentity,
        ]
    );
    assert_eq!(
        record.first_violation(&[Rule::MissingProfileIdentity, Rule::UnqualifiedSource]),
        Some(Violation::MissingProfileIdentity)
    );
    assert_eq!(
        record.first_violation(&[Rule::UnqualifiedSource, Rule::MissingProfileIdentity]),
        Some(Violation::UnqualifiedSource {
            evidence_source: Source::SignedRecord
        })
    );
    assert_eq!(record.first_violation(&[Rule::MissingReason]), None);
    assert_eq!(record.first_violation(&[]), None);
}

fn broker_record() -> InstanceCapabilityRecord {
    InstanceCapabilityRecord {
        capability_id: capability(),
        capability_version: "1.2.0".to_owned(),
        application_instance_id: ApplicationInstanceId::new(uuid(2)),
        identity: InstanceCapabilityIdentity::default(),
        revision: CapabilityRevision::new(3),
        state: InstanceCapabilityState::NotTested,
        source: InstanceEvidenceSource::PackageDeclaration,
        invalidated_by: CanonicalSet::from_iter([InstanceInvalidation::BinaryChanged]),
        disabled_reason: Nullable::some("not checked yet".to_owned()),
        observed_at: TimestampMs::new(1_760_000_000_000),
    }
}

/// Records that break two rules or more, and the first the broker reports.
#[test]
fn the_broker_validate_reports_the_first_broken_rule_in_its_own_order() {
    let digest_text = digest(0xcd);
    let mut cases: Vec<(&str, InstanceCapabilityRecord, CapabilityError)> = Vec::new();

    // A signed record that claims a usable state, names nothing that would make it stale and
    // names no profile: the source's overreach comes first.
    let mut record = broker_record();
    record.state = InstanceCapabilityState::QualifiedAvailable;
    record.source = InstanceEvidenceSource::SignedRecord;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "overreach before the profile",
        record,
        CapabilityError::UnqualifiedSource {
            evidence_source: InstanceEvidenceSource::SignedRecord,
        },
    ));

    // A declared version and no trigger: the declaration comes first.
    let mut record = broker_record();
    record.state = InstanceCapabilityState::VersionQualified;
    record.invalidated_by = CanonicalSet::new();
    cases.push((
        "declaration before no trigger",
        record,
        CapabilityError::DeclaredQualification,
    ));

    // A signed version with no trigger, no profile and no reason: no trigger comes first.
    let mut record = broker_record();
    record.state = InstanceCapabilityState::VersionQualified;
    record.source = InstanceEvidenceSource::SignedRecord;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "no trigger before the profile",
        record,
        CapabilityError::NoInvalidation,
    ));

    // A signed version with no profile and no reason: the profile comes first.
    let mut record = broker_record();
    record.state = InstanceCapabilityState::VersionQualified;
    record.source = InstanceEvidenceSource::SignedRecord;
    record.disabled_reason = Nullable::null();
    cases.push((
        "the profile before the reason",
        record,
        CapabilityError::MissingProfileIdentity,
    ));

    // No trigger and no reason from a probe: no trigger comes first.
    let mut record = broker_record();
    record.source = InstanceEvidenceSource::HostProbe;
    record.invalidated_by = CanonicalSet::new();
    record.disabled_reason = Nullable::null();
    cases.push((
        "no trigger before the reason",
        record,
        CapabilityError::NoInvalidation,
    ));

    // No reason, and then a reason too long once there is a profile and a trigger.
    let mut record = broker_record();
    record.disabled_reason = Nullable::null();
    cases.push((
        "no reason",
        record,
        CapabilityError::MissingReason {
            state: InstanceCapabilityState::NotTested,
        },
    ));
    let mut record = broker_record();
    record.disabled_reason = Nullable::some("x".repeat(MAX_BROKER_REASON_LEN + 1));
    cases.push((
        "a reason too long",
        record,
        CapabilityError::ReasonTooLong {
            length: MAX_BROKER_REASON_LEN + 1,
            limit: MAX_BROKER_REASON_LEN,
        },
    ));
    // A profile named by a signed record satisfies the rule.
    let mut signed = broker_record();
    signed.state = InstanceCapabilityState::VersionQualified;
    signed.source = InstanceEvidenceSource::SignedRecord;
    signed.identity.qualification_profile_digest = Nullable::some(digest_text);
    assert_eq!(signed.validate(), Ok(()));

    for (name, record, expected) in cases {
        assert_eq!(record.validate(), Err(expected), "{name}");
    }
    assert_eq!(broker_record().validate(), Ok(()));
}

// ---------------------------------------------------------------------------------------------
// The catalogue's view
// ---------------------------------------------------------------------------------------------

fn catalogue_view() -> PluginCapabilityEvidence {
    PluginCapabilityEvidence {
        capability: capability(),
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
        package_digest: hex("ab"),
        profile_digest: Nullable::some(hex("cd")),
        invalidated_by: vec![
            PluginInvalidationTrigger::ProfileChanged,
            PluginInvalidationTrigger::BindingChanged,
            PluginInvalidationTrigger::SchemaChanged,
        ],
        disabled_reason: Nullable::some("qualified for the release, not for this host".to_owned()),
        observed_at_ms: TimestampMs::new(1_760_000_000_000),
    }
}

#[test]
fn the_catalogue_view_reads_to_the_record_and_back() {
    let view = catalogue_view();
    let record = Record::try_from(&view).expect("the view reads");
    assert_eq!(record.capability_id, capability());
    assert_eq!(record.capability_version, Version::Text("1.2.0".to_owned()));
    assert_eq!(record.revision, CapabilityRevision::new(3));
    assert_eq!(record.state, State::VersionQualified);
    assert_eq!(record.source, Source::SignedRecord);
    assert_eq!(record.subject.environment_id, Some(environment()));
    assert_eq!(record.subject.application.as_deref(), Some("Codex"));
    assert_eq!(record.subject.terminal.as_deref(), Some("xterm"));
    assert_eq!(
        record.subject.desktop_generation.as_deref(),
        Some("generation-4")
    );
    assert_eq!(
        record.identity.package_digest,
        Some(Digest::Bytes(digest(0xab)))
    );
    assert_eq!(
        record.identity.profile_digest,
        Some(Digest::Bytes(digest(0xcd)))
    );
    // The written order stays, and so does the reason's text.
    assert_eq!(
        record.invalidated_by,
        vec![
            Trigger::ProfileChanged,
            Trigger::BindingChanged,
            Trigger::SchemaChanged
        ]
    );
    assert_eq!(
        record.disabled_reason,
        Some(Reason::Plain(
            "qualified for the release, not for this host".to_owned()
        ))
    );
    assert_eq!(record.observed_at, TimestampMs::new(1_760_000_000_000));
    assert_eq!(
        PluginCapabilityEvidence::try_from(&record).expect("the record writes"),
        view
    );

    // The shape writes no digest as the empty text, and no profile and no reason as null.
    let mut bare = catalogue_view();
    bare.package_digest = String::new();
    bare.profile_digest = Nullable::null();
    bare.disabled_reason = Nullable::null();
    bare.invalidated_by = vec![];
    bare.subject.application = Nullable::null();
    bare.subject.terminal = Nullable::null();
    bare.subject.desktop_generation = Nullable::null();
    let record = Record::try_from(&bare).expect("the view reads");
    assert_eq!(record.identity.package_digest, None);
    assert_eq!(record.identity.profile_digest, None);
    assert_eq!(record.disabled_reason, None);
    assert_eq!(record.invalidated_by, vec![]);
    assert_eq!(
        PluginCapabilityEvidence::try_from(&record).expect("the record writes"),
        bare
    );
}

#[test]
fn the_catalogue_view_refuses_what_it_cannot_carry() {
    let mut record = base();
    record.subject.environment_id = None;
    assert_eq!(
        PluginCapabilityEvidence::try_from(&record),
        Err(ViewError::NoEnvironment {
            view: View::Catalogue
        })
    );
    let mut record = base();
    record.capability_version = Version::Number(1);
    assert_eq!(
        PluginCapabilityEvidence::try_from(&record),
        Err(ViewError::NumberVersion {
            view: View::Catalogue
        })
    );
    let mut record = base();
    record.disabled_reason = Some(Reason::Composed(Sentence::new().stated("a sentence")));
    assert_eq!(
        PluginCapabilityEvidence::try_from(&record),
        Err(ViewError::ComposedReason {
            view: View::Catalogue
        })
    );
}

/// Text a package or profile digest of the catalogue's shape can hold and no digest parser reads.
fn odd_digest_texts() -> Vec<String> {
    vec![
        "sha256:ab".to_owned(),
        format!("sha256:{}", hex("ab")),
        hex("AB"),
        "ab".repeat(31),
        hex("ab") + "0",
        "not a digest".to_owned(),
        " ".to_owned(),
    ]
}

#[test]
fn the_catalogue_view_keeps_the_digest_text_it_was_given() {
    for text in odd_digest_texts() {
        let mut view = catalogue_view();
        view.package_digest = text.clone();
        view.profile_digest = Nullable::some(text.clone());
        let record = Record::try_from(&view);
        assert_eq!(
            record
                .as_ref()
                .map(|record| record.identity.package_digest.clone()),
            Ok(Some(Digest::Text(text.clone()))),
            "{text:?}: the package digest stays as written"
        );
        assert_eq!(
            record
                .as_ref()
                .map(|record| record.identity.profile_digest.clone()),
            Ok(Some(Digest::Text(text.clone()))),
            "{text:?}: the profile digest stays as written"
        );
        assert_eq!(
            record.and_then(|record| PluginCapabilityEvidence::try_from(&record)),
            Ok(view),
            "{text:?}: the text goes back as it came"
        );
    }

    // The bare lower-case hexadecimal form is 32 bytes, in the one form that a digest has.
    let record = Record::try_from(&catalogue_view());
    assert_eq!(
        record.map(|record| record.identity.package_digest),
        Ok(Some(Digest::Bytes(digest(0xab))))
    );

    // The empty profile digest is a digest that names nothing, and is not the null one; the
    // empty package digest is the shape's way to name none.
    let mut view = catalogue_view();
    view.package_digest = String::new();
    view.profile_digest = Nullable::some(String::new());
    let record = Record::try_from(&view);
    assert_eq!(
        record
            .as_ref()
            .map(|record| record.identity.profile_digest.clone()),
        Ok(Some(Digest::Text(String::new())))
    );
    assert_eq!(
        record
            .as_ref()
            .map(|record| record.identity.package_digest.clone()),
        Ok(None)
    );
    assert_eq!(
        record.and_then(|record| PluginCapabilityEvidence::try_from(&record)),
        Ok(view)
    );
}

#[test]
fn the_catalogue_goldens_read_to_the_record_and_back() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/capability-record/catalogue.json");
    let text = std::fs::read_to_string(&path).expect("the catalogue golden is readable");
    let golden: serde_json::Value = serde_json::from_str(&text).expect("the golden is JSON");
    let records = golden["records"]
        .as_object()
        .expect("the golden has records");
    assert!(!records.is_empty(), "the golden holds records");
    for (name, entry) in records {
        let view: PluginCapabilityEvidence =
            serde_json::from_value(entry["json"].clone()).expect("the golden reads as evidence");
        assert_eq!(
            Record::try_from(&view).and_then(|record| PluginCapabilityEvidence::try_from(&record)),
            Ok(view),
            "{name}: the golden goes through the record and comes back whole"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The broker's view
// ---------------------------------------------------------------------------------------------

fn full_broker_record() -> InstanceCapabilityRecord {
    let mut view = broker_record();
    view.state = InstanceCapabilityState::VersionQualified;
    view.source = InstanceEvidenceSource::SignedRecord;
    view.invalidated_by = CanonicalSet::from_iter([
        InstanceInvalidation::BindingChanged,
        InstanceInvalidation::BinaryChanged,
    ]);
    view.identity = InstanceCapabilityIdentity {
        binary_digest: Nullable::some(digest(0x11)),
        schema_version: Nullable::some(MethodTableVersionText("2.1.278".to_owned())),
        plugin_id: Nullable::some(PluginId::new("kalareach/claude-code").expect("a plugin")),
        package_digest: Nullable::some(digest(0x22)),
        publisher_id: Nullable::some(PublisherId::new("kalareach").expect("a publisher")),
        qualification_profile_digest: Nullable::some(digest(0x33)),
        profile_id: Nullable::some(LaunchProfileId::new("launch-profile-1").expect("a profile")),
        binding_id: Nullable::some(BrokerBindingId::new(uuid(9))),
        binding_revision: Nullable::some(AgentBindingRevision::new(8)),
        desktop_generation: Nullable::some(U64::new(7)),
        os_permission_held: Nullable::some(true),
    };
    view
}

#[test]
fn the_broker_view_reads_to_the_record_and_back() {
    let view = full_broker_record();
    let record = Record::from(&view);
    assert_eq!(record.capability_id, capability());
    assert_eq!(record.capability_version, Version::Text("1.2.0".to_owned()));
    assert_eq!(
        record.subject.application_instance_id,
        Some(ApplicationInstanceId::new(uuid(2)))
    );
    assert_eq!(record.subject.environment_id, None);
    assert_eq!(record.revision, CapabilityRevision::new(3));
    assert_eq!(record.state, State::VersionQualified);
    assert_eq!(record.source, Source::SignedRecord);
    assert_eq!(
        record.invalidated_by,
        vec![Trigger::BinaryChanged, Trigger::BindingChanged]
    );
    assert_eq!(
        record.disabled_reason,
        Some(Reason::Plain("not checked yet".to_owned()))
    );
    assert_eq!(record.observed_at, TimestampMs::new(1_760_000_000_000));
    let identity = &record.identity;
    assert_eq!(identity.binary_digest, Some(digest(0x11)));
    assert_eq!(identity.schema_version.as_deref(), Some("2.1.278"));
    assert_eq!(identity.plugin_id.as_deref(), Some("kalareach/claude-code"));
    assert_eq!(identity.package_digest, Some(Digest::Bytes(digest(0x22))));
    assert_eq!(identity.publisher_id.as_deref(), Some("kalareach"));
    assert_eq!(identity.profile_digest, Some(Digest::Bytes(digest(0x33))));
    assert_eq!(
        identity.launch_profile_id,
        Some(LaunchProfileId::new("launch-profile-1").expect("a profile"))
    );
    assert_eq!(identity.binding_id, Some(BrokerBindingId::new(uuid(9))));
    assert_eq!(identity.binding_revision, Some(8));
    // The two members no writer sets stay on the record, and come back.
    assert_eq!(identity.desktop_generation, Some(U64::new(7)));
    assert_eq!(identity.os_permission_held, Some(true));
    let back = InstanceCapabilityRecord::try_from(&record).expect("the record writes");
    assert_eq!(back, {
        let mut sorted = view.clone();
        sorted.invalidated_by = CanonicalSet::from_iter([
            InstanceInvalidation::BinaryChanged,
            InstanceInvalidation::BindingChanged,
        ]);
        sorted
    });

    // The default identity, the writers' own, comes back as it went.
    let plain = broker_record();
    let record = Record::from(&plain);
    assert_eq!(record.identity, Identity::default());
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record).expect("the record writes"),
        plain
    );
}

#[test]
fn the_broker_view_refuses_what_it_cannot_carry() {
    let mut record = base();
    record.subject.application_instance_id = None;
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::NoApplicationInstance)
    );
    let mut with_instance = base();
    with_instance.subject.application_instance_id = Some(ApplicationInstanceId::new(uuid(2)));
    assert!(InstanceCapabilityRecord::try_from(&with_instance).is_ok());

    let mut record = with_instance.clone();
    record.capability_version = Version::Number(1);
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::NumberVersion { view: View::Broker })
    );
    let mut record = with_instance.clone();
    record.disabled_reason = Some(Reason::Composed(Sentence::new().stated("a sentence")));
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::ComposedReason { view: View::Broker })
    );
    // A text the broker's typed members refuse.
    let mut record = with_instance.clone();
    record.identity.plugin_id = Some(String::new());
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::Invalid {
            view: View::Broker,
            member: "plugin_id",
            text: String::new(),
        })
    );
    let mut record = with_instance.clone();
    record.identity.publisher_id = Some(String::new());
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::Invalid {
            view: View::Broker,
            member: "publisher_id",
            text: String::new(),
        })
    );
    // A digest the broker's 32 bytes cannot hold: the catalogue's text is refused, by member.
    let mut record = with_instance.clone();
    record.identity.package_digest = Some(Digest::Text("sha256:ab".to_owned()));
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::Invalid {
            view: View::Broker,
            member: "package_digest",
            text: "sha256:ab".to_owned(),
        })
    );
    let mut record = with_instance;
    record.identity.profile_digest = Some(Digest::Text(String::new()));
    assert_eq!(
        InstanceCapabilityRecord::try_from(&record),
        Err(ViewError::Invalid {
            view: View::Broker,
            member: "profile_digest",
            text: String::new(),
        })
    );
}

// ---------------------------------------------------------------------------------------------
// The desktop's view
// ---------------------------------------------------------------------------------------------

fn desktop_view() -> CapabilityRecord {
    CapabilityRecord {
        capability: CapabilityId::new("desktop.screen_capture/1").expect("a capability"),
        version: U64::new(1),
        subject: CapabilitySubject {
            environment_id: environment(),
            desktop_session_id: Nullable::some(DesktopSessionId::new("desktop-1").expect("an id")),
            session_id: Nullable::some(SessionId::new(uuid(4))),
            application: Nullable::some("Codex".to_owned()),
            terminal: Nullable::some("xterm".to_owned()),
        },
        revision: CapabilityRevision::new(5),
        state: CapabilityState::TemporarilyUnavailable,
        evidence_source: CapabilityEvidenceSource::PlatformQuery,
        identity: CapabilityIdentity {
            binary: Nullable::some("/usr/bin/maim".to_owned()),
            version: Nullable::some(Sentence::new().stated("a file of 42 bytes")),
            package: Nullable::some("kalareach.desktop".to_owned()),
            schema: Nullable::some("1".to_owned()),
            profile: Nullable::some(WorkerProfile::DesktopBound),
        },
        // The order is the order the worker wrote them in, not the sorted one.
        invalidation: vec![
            CapabilityInvalidation::WorkerProfile,
            CapabilityInvalidation::OsPermission,
            CapabilityInvalidation::BinaryIdentity,
            CapabilityInvalidation::DesktopGeneration,
        ],
        disabled_reason: Nullable::some(Sentence::new().stated("the screen is locked")),
        observed_at_ms: TimestampMs::new(1_760_000_000_000),
    }
}

#[test]
fn the_desktop_view_reads_to_the_record_and_back() {
    let view = desktop_view();
    let record = Record::from(&view);
    assert_eq!(
        record.capability_id,
        CapabilityId::new("desktop.screen_capture/1").expect("a capability")
    );
    assert_eq!(record.capability_version, Version::Number(1));
    assert_eq!(record.state, State::TemporarilyUnavailable);
    assert_eq!(record.source, Source::PlatformQuery);
    assert_eq!(record.subject.environment_id, Some(environment()));
    assert_eq!(
        record.subject.desktop_session_id,
        Some(DesktopSessionId::new("desktop-1").expect("an id"))
    );
    assert_eq!(record.subject.session_id, Some(SessionId::new(uuid(4))));
    assert_eq!(record.subject.application.as_deref(), Some("Codex"));
    assert_eq!(record.subject.terminal.as_deref(), Some("xterm"));
    assert_eq!(record.identity.binary.as_deref(), Some("/usr/bin/maim"));
    assert_eq!(
        record.identity.plugin_id.as_deref(),
        Some("kalareach.desktop")
    );
    assert_eq!(record.identity.schema_version.as_deref(), Some("1"));
    assert_eq!(
        record.identity.worker_profile,
        Some(WorkerProfile::DesktopBound)
    );
    // The written order is the record's order.
    assert_eq!(
        record.invalidated_by,
        vec![
            Trigger::WorkerProfile,
            Trigger::OsPermissionChanged,
            Trigger::BinaryChanged,
            Trigger::DesktopGenerationChanged,
        ]
    );

    // A sentence the host composed stays composed in the record and in the view that comes back:
    // the record holds the sentence itself, never its text rebuilt by a read.
    let reason = match &record.disabled_reason {
        Some(Reason::Composed(sentence)) => sentence,
        other => panic!("a composed reason, not {other:?}"),
    };
    assert_eq!(reason.as_str(), "the screen is locked");
    assert!(reason.composed_here());
    let version = record.identity.binary_version.as_ref().expect("a version");
    assert_eq!(version.as_str(), "a file of 42 bytes");
    assert!(version.composed_here());

    let back = CapabilityRecord::try_from(&record).expect("the record writes");
    assert_eq!(back, view);
    for sentence in [&back.disabled_reason, &back.identity.version] {
        assert!(sentence.0.as_ref().expect("a sentence").composed_here());
    }

    // A sentence that arrived stays arrived.
    let arrived: Sentence = serde_json::from_value(serde_json::json!("the screen is locked"))
        .expect("a sentence reads");
    assert!(!arrived.composed_here());
    let mut view = desktop_view();
    view.disabled_reason = Nullable::some(arrived);
    let back = CapabilityRecord::try_from(&Record::from(&view)).expect("the record writes");
    assert_eq!(back, view);
    assert!(
        !back
            .disabled_reason
            .0
            .as_ref()
            .expect("a sentence")
            .composed_here()
    );

    // The desktop's records that name nothing come back as they went.
    let mut bare = desktop_view();
    bare.identity = CapabilityIdentity::none();
    bare.disabled_reason = Nullable::null();
    bare.invalidation = vec![];
    bare.state = CapabilityState::QualifiedAvailable;
    assert_eq!(
        CapabilityRecord::try_from(&Record::from(&bare)).expect("the record writes"),
        bare
    );
}

#[test]
fn the_desktop_view_refuses_what_it_cannot_carry() {
    let desktop_base = || {
        let mut record = Record::from(&desktop_view());
        record.disabled_reason = Some(Reason::Composed(Sentence::new().stated("a sentence")));
        record
    };
    assert!(CapabilityRecord::try_from(&desktop_base()).is_ok());

    let mut record = desktop_base();
    record.subject.environment_id = None;
    assert_eq!(
        CapabilityRecord::try_from(&record),
        Err(ViewError::NoEnvironment {
            view: View::Desktop
        })
    );
    let mut record = desktop_base();
    record.capability_version = Version::Text("1.0.0".to_owned());
    assert_eq!(
        CapabilityRecord::try_from(&record),
        Err(ViewError::TextVersion)
    );
    let mut record = desktop_base();
    record.disabled_reason = Some(Reason::Plain("a plain reason".to_owned()));
    assert_eq!(
        CapabilityRecord::try_from(&record),
        Err(ViewError::PlainReason)
    );
    // The desktop names no version-qualified state, no live binding and no package declaration, and
    // no profile trigger.
    let mut record = desktop_base();
    record.state = State::VersionQualified;
    assert_eq!(
        CapabilityRecord::try_from(&record),
        Err(ViewError::State {
            view: View::Desktop,
            state: State::VersionQualified
        })
    );
    for source in [Source::LiveBinding, Source::PackageDeclaration] {
        let mut record = desktop_base();
        record.source = source;
        assert_eq!(
            CapabilityRecord::try_from(&record),
            Err(ViewError::Source {
                view: View::Desktop,
                evidence_source: source
            })
        );
    }
    let mut record = desktop_base();
    record.invalidated_by = vec![Trigger::BinaryChanged, Trigger::ProfileChanged];
    assert_eq!(
        CapabilityRecord::try_from(&record),
        Err(ViewError::Trigger {
            view: View::Desktop,
            trigger: Trigger::ProfileChanged
        })
    );
}

// ---------------------------------------------------------------------------------------------
// The vocabulary at the views, and what a view has no place for
// ---------------------------------------------------------------------------------------------

#[test]
fn each_view_names_the_vocabulary_it_can_and_refuses_the_rest() {
    let with_instance = {
        let mut record = base();
        record.subject.application_instance_id = Some(ApplicationInstanceId::new(uuid(2)));
        record
    };
    let desktop_base = {
        let mut record = Record::from(&desktop_view());
        record.invalidated_by = vec![Trigger::BinaryChanged];
        record
    };

    // States: the catalogue and the broker name all seven, the desktop six.
    for state in State::ALL {
        let mut record = with_instance.clone();
        record.state = state;
        let catalogue = PluginCapabilityEvidence::try_from(&record);
        assert_eq!(
            catalogue.as_ref().ok().map(|view| view.state.as_str()),
            Some(state.as_str()),
            "the catalogue names {state}: {catalogue:?}"
        );
        let broker = InstanceCapabilityRecord::try_from(&record);
        assert_eq!(
            broker.as_ref().ok().map(|view| view.state.as_str()),
            Some(state.as_str()),
            "the broker names {state}: {broker:?}"
        );
        assert_eq!(
            broker.as_ref().ok().map(|view| Record::from(view).state),
            Some(state)
        );
        assert_eq!(
            catalogue
                .as_ref()
                .ok()
                .and_then(|view| Record::try_from(view).ok())
                .map(|read| read.state),
            Some(state)
        );

        let mut record = desktop_base.clone();
        record.state = state;
        let desktop = CapabilityRecord::try_from(&record);
        if state == State::VersionQualified {
            assert!(matches!(desktop, Err(ViewError::State { .. })), "{state}");
        } else {
            assert_eq!(
                desktop.as_ref().ok().map(|view| view.state.as_str()),
                Some(state.as_str()),
                "the desktop names {state}: {desktop:?}"
            );
            assert_eq!(
                desktop.as_ref().ok().map(|view| Record::from(view).state),
                Some(state)
            );
        }
    }

    // Sources: the catalogue and the broker name the four they share, and spell them alike. The
    // desktop names four others, in its own words.
    let desktop_names = [
        (Source::HostProbe, Some("disclosed_probe")),
        (Source::LiveBinding, None),
        (Source::SignedRecord, Some("signed_compatibility_record")),
        (Source::PackageDeclaration, None),
        (Source::PlatformQuery, Some("platform_query")),
        (Source::NotProbed, Some("not_probed")),
    ];
    for (source, desktop_name) in desktop_names {
        let mut record = with_instance.clone();
        record.source = source;
        let shared = !matches!(source, Source::PlatformQuery | Source::NotProbed);
        let catalogue = PluginCapabilityEvidence::try_from(&record);
        let broker = InstanceCapabilityRecord::try_from(&record);
        if shared {
            assert_eq!(
                catalogue.as_ref().ok().map(|view| view.source.as_str()),
                Some(source.as_str()),
                "the catalogue names {source}: {catalogue:?}"
            );
            assert_eq!(
                broker.as_ref().ok().map(|view| view.source.as_str()),
                Some(source.as_str()),
                "the broker names {source}: {broker:?}"
            );
            assert_eq!(
                broker.as_ref().ok().map(|view| Record::from(view).source),
                Some(source)
            );
            assert_eq!(
                catalogue
                    .as_ref()
                    .ok()
                    .and_then(|view| Record::try_from(view).ok())
                    .map(|read| read.source),
                Some(source)
            );
        } else {
            assert_eq!(
                catalogue,
                Err(ViewError::Source {
                    view: View::Catalogue,
                    evidence_source: source
                })
            );
            assert_eq!(
                broker,
                Err(ViewError::Source {
                    view: View::Broker,
                    evidence_source: source
                })
            );
        }
        let mut record = desktop_base.clone();
        record.source = source;
        let desktop = CapabilityRecord::try_from(&record);
        match desktop_name {
            Some(name) => {
                assert_eq!(
                    desktop
                        .as_ref()
                        .ok()
                        .map(|view| view.evidence_source.as_str()),
                    Some(name),
                    "the desktop names {source}: {desktop:?}"
                );
                assert_eq!(
                    desktop.as_ref().ok().map(|view| Record::from(view).source),
                    Some(source)
                );
            }
            None => assert_eq!(
                desktop,
                Err(ViewError::Source {
                    view: View::Desktop,
                    evidence_source: source
                })
            ),
        }
    }

    // Triggers: the catalogue names six, the broker two, the desktop six in its own words.
    let desktop_triggers = [
        (Trigger::BinaryChanged, Some("binary_identity")),
        (Trigger::BindingChanged, Some("binding_identity")),
        (Trigger::SchemaChanged, Some("package_schema")),
        (Trigger::OsPermissionChanged, Some("os_permission")),
        (
            Trigger::DesktopGenerationChanged,
            Some("desktop_generation"),
        ),
        (Trigger::ProfileChanged, None),
        (Trigger::WorkerProfile, Some("worker_profile")),
    ];
    for (trigger, desktop_name) in desktop_triggers {
        let mut record = with_instance.clone();
        record.invalidated_by = vec![trigger];
        let catalogue = PluginCapabilityEvidence::try_from(&record);
        if trigger == Trigger::WorkerProfile {
            assert_eq!(
                catalogue,
                Err(ViewError::Trigger {
                    view: View::Catalogue,
                    trigger
                })
            );
        } else {
            assert_eq!(
                catalogue
                    .as_ref()
                    .ok()
                    .and_then(|view| view.invalidated_by.first())
                    .map(|name| name.as_str()),
                Some(trigger.as_str()),
                "the catalogue names {trigger}: {catalogue:?}"
            );
            assert_eq!(
                catalogue
                    .as_ref()
                    .ok()
                    .and_then(|view| Record::try_from(view).ok())
                    .map(|read| read.invalidated_by),
                Some(vec![trigger])
            );
        }
        let broker = InstanceCapabilityRecord::try_from(&record);
        if matches!(trigger, Trigger::BinaryChanged | Trigger::BindingChanged) {
            assert_eq!(
                broker
                    .as_ref()
                    .ok()
                    .and_then(|view| view.invalidated_by.iter().next())
                    .map(|name| name.as_str()),
                Some(trigger.as_str()),
                "the broker names {trigger}: {broker:?}"
            );
            assert_eq!(
                broker
                    .as_ref()
                    .ok()
                    .map(|view| Record::from(view).invalidated_by),
                Some(vec![trigger])
            );
        } else {
            assert_eq!(
                broker,
                Err(ViewError::Trigger {
                    view: View::Broker,
                    trigger
                })
            );
        }
        let mut record = desktop_base.clone();
        record.invalidated_by = vec![trigger];
        let desktop = CapabilityRecord::try_from(&record);
        match desktop_name {
            Some(name) => {
                assert_eq!(
                    desktop
                        .as_ref()
                        .ok()
                        .and_then(|view| view.invalidation.first())
                        .map(|named| named.as_str()),
                    Some(name),
                    "the desktop names {trigger}: {desktop:?}"
                );
                assert_eq!(
                    desktop
                        .as_ref()
                        .ok()
                        .map(|view| Record::from(view).invalidated_by),
                    Some(vec![trigger])
                );
            }
            None => assert_eq!(
                desktop,
                Err(ViewError::Trigger {
                    view: View::Desktop,
                    trigger
                })
            ),
        }
    }
}

#[test]
fn a_view_keeps_the_written_order_and_a_set_view_sorts_and_drops_repeats() {
    // The catalogue keeps the written order, repeats and all. The desktop's order is pinned in the
    // desktop's own round trip.
    let mut record = base();
    record.invalidated_by = vec![
        Trigger::SchemaChanged,
        Trigger::BinaryChanged,
        Trigger::SchemaChanged,
    ];
    let catalogue = PluginCapabilityEvidence::try_from(&record).expect("the catalogue writes");
    assert_eq!(
        catalogue.invalidated_by,
        vec![
            PluginInvalidationTrigger::SchemaChanged,
            PluginInvalidationTrigger::BinaryChanged,
            PluginInvalidationTrigger::SchemaChanged,
        ]
    );
    assert_eq!(
        Record::try_from(&catalogue)
            .expect("it reads")
            .invalidated_by,
        record.invalidated_by
    );

    // The broker's view is a set: ascending, once each.
    record.invalidated_by = vec![
        Trigger::BindingChanged,
        Trigger::BinaryChanged,
        Trigger::BindingChanged,
    ];
    record.subject.application_instance_id = Some(ApplicationInstanceId::new(uuid(2)));
    let broker = InstanceCapabilityRecord::try_from(&record).expect("the broker writes");
    assert_eq!(
        Record::from(&broker).invalidated_by,
        vec![Trigger::BinaryChanged, Trigger::BindingChanged]
    );
}

#[test]
fn a_view_drops_the_members_it_has_no_place_for() {
    // A record that names every member, read through each view: the view keeps its own members.
    let mut full = Record::from(&full_broker_record());
    full.subject.environment_id = Some(environment());
    full.subject.application = Some("Codex".to_owned());
    full.subject.terminal = Some("xterm".to_owned());
    full.subject.desktop_generation = Some("generation-4".to_owned());
    full.subject.desktop_session_id = Some(DesktopSessionId::new("desktop-1").expect("an id"));
    full.subject.session_id = Some(SessionId::new(uuid(4)));
    full.identity.binary = Some("/usr/bin/maim".to_owned());
    full.identity.worker_profile = Some(WorkerProfile::DesktopBound);
    full.disabled_reason = Some(Reason::Plain("a reason".to_owned()));

    // The catalogue carries the environment, application, terminal and generation, the two digests,
    // the reason and the triggers, and nothing of the rest.
    let catalogue = PluginCapabilityEvidence::try_from(&full).expect("the catalogue writes");
    let read = Record::try_from(&catalogue).expect("it reads");
    let mut expected = base();
    expected.capability_version = Version::Text("1.2.0".to_owned());
    expected.subject.application = Some("Codex".to_owned());
    expected.subject.terminal = Some("xterm".to_owned());
    expected.subject.desktop_generation = Some("generation-4".to_owned());
    expected.state = State::VersionQualified;
    expected.source = Source::SignedRecord;
    expected.invalidated_by = vec![Trigger::BinaryChanged, Trigger::BindingChanged];
    expected.disabled_reason = Some(Reason::Plain("a reason".to_owned()));
    expected.identity.package_digest = Some(Digest::Bytes(digest(0x22)));
    expected.identity.profile_digest = Some(Digest::Bytes(digest(0x33)));
    assert_eq!(read, expected);

    // The broker carries the instance and its identity, and nothing of the subject beyond it.
    let broker = InstanceCapabilityRecord::try_from(&full).expect("the broker writes");
    let read = Record::from(&broker);
    assert_eq!(
        read.subject,
        Subject {
            application_instance_id: Some(ApplicationInstanceId::new(uuid(2))),
            ..Subject::default()
        }
    );
    assert_eq!(read.identity.binary, None);
    assert_eq!(read.identity.worker_profile, None);
    assert_eq!(read.identity.binding_revision, Some(8));
}
