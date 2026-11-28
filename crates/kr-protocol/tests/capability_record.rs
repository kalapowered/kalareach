//! Goldens of the capability record's three wire shapes.
//!
//! The catalogue's evidence (`plugin.capabilities`), the broker's per-installation record
//! (`agent.capabilities`) and the desktop's record (`environment.capabilities`) are each pinned in
//! `fixtures/capability-record/` as JSON and as canonical CBOR. A record serialises to its golden,
//! the golden reads back to the record, and a member or a value the shape does not name is refused.
//! JSON alone cannot show the wire's bytes: a `U64` is a decimal string in JSON and an unsigned
//! integer in CBOR, so the CBOR goldens stand beside the JSON ones.

use std::collections::BTreeSet;
use std::path::PathBuf;

use kr_cbor::Limits;
use kr_protocol::broker::{
    InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation, MethodTableVersionText,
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
use serde_json::Value;

fn golden(shape: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/capability-record")
        .join(format!("{shape}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn golden_names(golden: &Value) -> BTreeSet<String> {
    golden["records"]
        .as_object()
        .expect("a records object")
        .keys()
        .cloned()
        .collect()
}

fn uuid(number: u8) -> Uuid {
    Uuid::from_bytes([number; 16])
}

fn capability(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("a capability identifier")
}

fn digest_text() -> String {
    format!("sha256:{}", "ab".repeat(32))
}

/// Every member of a desktop record as text, each sentence as its words alone. Whether a sentence
/// is this build's own is a flag that the record's equality and its debug form both carry, so the
/// cases compare the members here and check the flag of each sentence apart.
fn members(record: &CapabilityRecord) -> String {
    fn words(sentence: &Nullable<Sentence>) -> Option<&str> {
        sentence.0.as_ref().map(Sentence::as_str)
    }
    format!(
        "{:?} {:?}",
        (
            &record.capability,
            &record.version,
            &record.subject,
            &record.revision,
            &record.state,
            &record.evidence_source,
            &record.invalidation,
        ),
        (
            &record.identity.binary,
            words(&record.identity.version),
            &record.identity.package,
            &record.identity.schema,
            &record.identity.profile,
            words(&record.disabled_reason),
            &record.observed_at_ms,
        )
    )
}

/// The sentences of a desktop record, the reason and the identity's version, where it has them.
fn sentences(record: &CapabilityRecord) -> Vec<&Sentence> {
    [&record.disabled_reason, &record.identity.version]
        .into_iter()
        .filter_map(|sentence| sentence.0.as_ref())
        .collect()
}

/// A number past 2^53, which a JSON number cannot carry and a JSON string can.
const LARGE: u64 = 9_007_199_254_740_993;

fn catalogue_cases() -> Vec<(&'static str, PluginCapabilityEvidence)> {
    use PluginCapabilityState as S;
    use PluginEvidenceSource as E;
    use PluginInvalidationTrigger as T;
    let record =
        |state: S, source: E, triggers: &[T], reason: Option<&str>| PluginCapabilityEvidence {
            capability: capability("plugin.terminal.stream/1"),
            capability_version: "1.2.0".to_owned(),
            revision: CapabilityRevision::new(3),
            subject: PluginEvidenceSubject {
                environment_id: EnvironmentId::new(uuid(1)),
                application: Nullable::null(),
                terminal: Nullable::null(),
                desktop_generation: Nullable::null(),
            },
            state,
            source,
            package_digest: digest_text(),
            profile_digest: Nullable::null(),
            invalidated_by: triggers.to_vec(),
            disabled_reason: reason
                .map_or_else(Nullable::null, |text| Nullable::some(text.to_owned())),
            observed_at_ms: TimestampMs::new(1_760_000_000_000),
        };
    let mut signed = record(
        S::VersionQualified,
        E::SignedRecord,
        &[T::ProfileChanged, T::BindingChanged, T::SchemaChanged],
        Some("this release was qualified against it, and this host has not been checked"),
    );
    signed.profile_digest = Nullable::some(format!("sha256:{}", "cd".repeat(32)));
    let mut populated = record(
        S::Incompatible,
        E::LiveBinding,
        &[
            T::ProfileChanged,
            T::BinaryChanged,
            T::DesktopGenerationChanged,
            T::BindingChanged,
            T::OsPermissionChanged,
            T::SchemaChanged,
        ],
        Some("the installed version cannot support it"),
    );
    populated.subject.application = Nullable::some("Codex 1.4".to_owned());
    populated.subject.terminal = Nullable::some("zsh".to_owned());
    populated.subject.desktop_generation = Nullable::some("7".to_owned());
    populated.profile_digest = Nullable::some(format!("sha256:{}", "ef".repeat(32)));
    populated.revision = CapabilityRevision::new(LARGE);
    vec![
        (
            "a-qualified-available",
            record(
                S::QualifiedAvailable,
                E::HostProbe,
                &[T::BinaryChanged, T::OsPermissionChanged],
                None,
            ),
        ),
        ("b-version-qualified", signed),
        (
            "c-missing-installation",
            record(
                S::MissingInstallation,
                E::PackageDeclaration,
                &[T::BindingChanged, T::SchemaChanged],
                Some("the application or bridge is not installed"),
            ),
        ),
        (
            "d-permission-required",
            record(
                S::PermissionRequired,
                E::HostProbe,
                &[T::OsPermissionChanged],
                Some("a permission has not been granted"),
            ),
        ),
        (
            "e-temporarily-unavailable",
            record(
                S::TemporarilyUnavailable,
                E::LiveBinding,
                &[T::DesktopGenerationChanged, T::BindingChanged],
                Some("it is not working right now"),
            ),
        ),
        (
            "f-not-tested-with-no-trigger",
            record(
                S::NotTested,
                E::PackageDeclaration,
                &[],
                Some(
                    "the package is installed offline and the catalogue has no qualification data for it",
                ),
            ),
        ),
        ("g-populated", populated),
    ]
}

fn broker_cases() -> Vec<(&'static str, InstanceCapabilityRecord)> {
    use InstanceCapabilityState as S;
    use InstanceEvidenceSource as E;
    use InstanceInvalidation as T;
    let record = |state: S,
                  source: E,
                  triggers: &[T],
                  reason: Option<&str>,
                  identity: InstanceCapabilityIdentity| InstanceCapabilityRecord {
        capability_id: capability("agent.approval"),
        capability_version: "1".to_owned(),
        application_instance_id: ApplicationInstanceId::new(uuid(2)),
        identity,
        revision: CapabilityRevision::new(5),
        state,
        source,
        invalidated_by: triggers.iter().copied().collect::<CanonicalSet<_>>(),
        disabled_reason: reason.map_or_else(Nullable::null, |text| Nullable::some(text.to_owned())),
        observed_at: TimestampMs::new(1_760_000_000_000),
    };
    let none = InstanceCapabilityIdentity::default;
    let signed_identity = InstanceCapabilityIdentity {
        qualification_profile_digest: Nullable::some(Digest256::from_bytes([6; 32])),
        publisher_id: Nullable::some(PublisherId::new("kalareach").expect("a publisher")),
        ..none()
    };
    let populated_identity = InstanceCapabilityIdentity {
        binary_digest: Nullable::some(Digest256::from_bytes([3; 32])),
        schema_version: Nullable::some(MethodTableVersionText("2.1.278".to_owned())),
        plugin_id: Nullable::some(PluginId::new("kalareach/claude-code").expect("a plugin")),
        package_digest: Nullable::some(Digest256::from_bytes([4; 32])),
        publisher_id: Nullable::some(PublisherId::new("kalareach").expect("a publisher")),
        qualification_profile_digest: Nullable::some(Digest256::from_bytes([6; 32])),
        profile_id: Nullable::some(LaunchProfileId::new("launch-profile-1").expect("a profile")),
        binding_id: Nullable::some(BrokerBindingId::new(uuid(9))),
        binding_revision: Nullable::some(AgentBindingRevision::new(8)),
        desktop_generation: Nullable::some(U64::new(LARGE)),
        os_permission_held: Nullable::some(true),
    };
    vec![
        (
            "a-qualified-available",
            record(
                S::QualifiedAvailable,
                E::HostProbe,
                &[T::BinaryChanged],
                None,
                none(),
            ),
        ),
        (
            "b-version-qualified",
            record(
                S::VersionQualified,
                E::SignedRecord,
                &[T::BindingChanged],
                Some("this release was qualified against it, and this host has not been checked"),
                signed_identity,
            ),
        ),
        (
            "c-missing-installation",
            record(
                S::MissingInstallation,
                E::PackageDeclaration,
                &[T::BinaryChanged, T::BindingChanged],
                Some("the application is not installed"),
                none(),
            ),
        ),
        (
            "d-permission-required",
            record(
                S::PermissionRequired,
                E::HostProbe,
                &[T::BindingChanged],
                Some("a permission has not been granted"),
                none(),
            ),
        ),
        (
            "e-incompatible",
            record(
                S::Incompatible,
                E::LiveBinding,
                &[T::BinaryChanged, T::BindingChanged],
                Some("the connection's table declares no way to queue a prompt"),
                none(),
            ),
        ),
        (
            "f-temporarily-unavailable",
            record(
                S::TemporarilyUnavailable,
                E::LiveBinding,
                &[T::BinaryChanged, T::BindingChanged],
                Some("the gateway connection that established this has ended"),
                none(),
            ),
        ),
        (
            "g-not-tested",
            record(
                S::NotTested,
                E::PackageDeclaration,
                &[T::BindingChanged],
                Some("nothing has tested it"),
                none(),
            ),
        ),
        (
            "h-populated",
            record(
                S::QualifiedAvailable,
                E::LiveBinding,
                &[T::BindingChanged, T::BinaryChanged],
                None,
                populated_identity,
            ),
        ),
    ]
}

fn desktop_cases() -> Vec<(&'static str, CapabilityRecord)> {
    use CapabilityEvidenceSource as E;
    use CapabilityInvalidation as T;
    use CapabilityState as S;
    let record = |name: &str, state: S, source: E, triggers: &[T], reason: Option<Sentence>| {
        CapabilityRecord {
            capability: capability(name),
            version: U64::new(1),
            subject: CapabilitySubject {
                environment_id: EnvironmentId::new(uuid(5)),
                desktop_session_id: Nullable::null(),
                session_id: Nullable::null(),
                application: Nullable::null(),
                terminal: Nullable::null(),
            },
            revision: CapabilityRevision::new(2),
            state,
            evidence_source: source,
            identity: CapabilityIdentity::none(),
            invalidation: triggers.to_vec(),
            disabled_reason: Nullable(reason),
            observed_at_ms: TimestampMs::new(1_760_000_000_000),
        }
    };
    let mut populated = record(
        "desktop.screen_capture",
        S::PermissionRequired,
        E::DisclosedProbe,
        &[
            T::WorkerProfile,
            T::OsPermission,
            T::DesktopGeneration,
            T::BinaryIdentity,
            T::PackageSchema,
            T::BindingIdentity,
        ],
        Some(Sentence::new().stated("the screen-recording permission is not held")),
    );
    populated.version = U64::new(LARGE);
    populated.revision = CapabilityRevision::new(LARGE);
    populated.subject = CapabilitySubject {
        environment_id: EnvironmentId::new(uuid(5)),
        desktop_session_id: Nullable::some(DesktopSessionId::new("desktop-1").expect("an id")),
        session_id: Nullable::some(SessionId::new(uuid(4))),
        application: Nullable::some("Codex".to_owned()),
        terminal: Nullable::some("zsh".to_owned()),
    };
    populated.identity = CapabilityIdentity {
        binary: Nullable::some("/usr/sbin/screencapture".to_owned()),
        version: Nullable::some(
            Sentence::new()
                .number(1234)
                .stated(" bytes, digest ")
                .hexadecimal(0x0123_4567_89ab_cdef),
        ),
        package: Nullable::some("kalareach/desktop".to_owned()),
        schema: Nullable::some("quartz".to_owned()),
        profile: Nullable::some(WorkerProfile::DesktopBound),
    };
    vec![
        (
            "a-qualified-available",
            record(
                "desktop.display_server",
                S::QualifiedAvailable,
                E::PlatformQuery,
                &[T::DesktopGeneration, T::WorkerProfile],
                None,
            ),
        ),
        (
            "b-missing-installation",
            record(
                "desktop.application_launch",
                S::MissingInstallation,
                E::PlatformQuery,
                &[T::DesktopGeneration, T::WorkerProfile, T::BinaryIdentity],
                Some(Sentence::new().stated(
                    "no installed launcher on this host starts an application on this desktop",
                )),
            ),
        ),
        ("c-permission-required-populated", populated),
        (
            "d-incompatible",
            record(
                "desktop.input_injection",
                S::Incompatible,
                E::SignedCompatibilityRecord,
                &[T::BindingIdentity, T::PackageSchema],
                Some(Sentence::new().stated("the installed version cannot support it")),
            ),
        ),
        (
            "e-temporarily-unavailable-in-reverse-order",
            record(
                "desktop.accessibility",
                S::TemporarilyUnavailable,
                E::PlatformQuery,
                &[T::WorkerProfile, T::DesktopGeneration],
                Some(Sentence::new().stated(
                    "the desktop is locked; the session and the processes it owns are unaffected",
                )),
            ),
        ),
        (
            "f-not-tested",
            record(
                "desktop.application_launch",
                S::NotTested,
                E::NotProbed,
                &[T::DesktopGeneration],
                Some(Sentence::new().stated("not checked: nothing has started an application")),
            ),
        ),
    ]
}

#[test]
fn the_catalogue_evidence_is_its_json_golden_both_ways() {
    let golden = golden("catalogue");
    let cases = catalogue_cases();
    assert_eq!(
        cases
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>(),
        golden_names(&golden),
        "the golden holds the cases the test builds, and no other"
    );
    let mut states = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut triggers = BTreeSet::new();
    for (name, value) in &cases {
        let entry = &golden["records"][*name]["json"];
        assert_eq!(
            &serde_json::to_value(value).expect("serialises"),
            entry,
            "{name}: the record serialises to its golden"
        );
        let read: PluginCapabilityEvidence =
            serde_json::from_value(entry.clone()).expect("the golden reads");
        assert_eq!(&read, value, "{name}: the golden reads back to the record");
        states.insert(value.state.as_str());
        sources.insert(value.source.as_str());
        triggers.extend(value.invalidated_by.iter().map(|trigger| trigger.as_str()));
    }
    assert_eq!(
        states,
        PluginCapabilityState::ALL
            .iter()
            .map(|state| state.as_str())
            .collect::<BTreeSet<_>>(),
        "every state is in a golden"
    );
    assert_eq!(
        sources,
        PluginEvidenceSource::ALL
            .iter()
            .map(|source| source.as_str())
            .collect::<BTreeSet<_>>(),
        "every source is in a golden"
    );
    assert_eq!(
        triggers,
        PluginInvalidationTrigger::ALL
            .iter()
            .map(|trigger| trigger.as_str())
            .collect::<BTreeSet<_>>(),
        "every trigger is in a golden"
    );
}

#[test]
fn the_catalogue_evidence_is_its_canonical_cbor_golden_both_ways() {
    let golden = golden("catalogue");
    for (name, value) in &catalogue_cases() {
        let wire = hex::decode(
            golden["records"][*name]["cbor"]
                .as_str()
                .expect("a hexadecimal text"),
        )
        .expect("hexadecimal");
        assert_eq!(
            kr_cbor::to_canonical_vec(value).expect("encodes"),
            wire,
            "{name}: the record encodes to its golden"
        );
        let read: PluginCapabilityEvidence =
            kr_cbor::from_canonical_slice(&wire, &Limits::DEFAULT).expect("the golden decodes");
        assert_eq!(&read, value, "{name}: the golden decodes to the record");
    }
}

#[test]
fn the_catalogue_evidence_refuses_a_member_and_a_value_it_does_not_name() {
    let golden = golden("catalogue");
    let entry = golden["records"]["a-qualified-available"]["json"].clone();
    let mut member = entry.clone();
    member["unexpected"] = Value::Bool(true);
    let refusal = serde_json::from_value::<PluginCapabilityEvidence>(member)
        .expect_err("an unknown member is refused");
    assert!(refusal.to_string().contains("unknown field"), "{refusal}");
    for place in ["state", "source"] {
        let mut value = entry.clone();
        value[place] = Value::String("not_a_value".to_owned());
        let refusal = serde_json::from_value::<PluginCapabilityEvidence>(value)
            .expect_err("an unknown value is refused");
        assert!(
            refusal.to_string().contains("unknown variant"),
            "{place}: {refusal}"
        );
    }
    let mut trigger = entry;
    trigger["invalidated_by"] = Value::Array(vec![Value::String("not_a_value".to_owned())]);
    let refusal = serde_json::from_value::<PluginCapabilityEvidence>(trigger)
        .expect_err("an unknown trigger is refused");
    assert!(refusal.to_string().contains("unknown variant"), "{refusal}");
}

#[test]
fn the_broker_record_is_its_json_golden_both_ways() {
    let golden = golden("broker");
    let cases = broker_cases();
    assert_eq!(
        cases
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>(),
        golden_names(&golden),
        "the golden holds the cases the test builds, and no other"
    );
    let mut states = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut triggers = BTreeSet::new();
    for (name, value) in &cases {
        let entry = &golden["records"][*name]["json"];
        assert_eq!(
            &serde_json::to_value(value).expect("serialises"),
            entry,
            "{name}: the record serialises to its golden"
        );
        let read: InstanceCapabilityRecord =
            serde_json::from_value(entry.clone()).expect("the golden reads");
        assert_eq!(&read, value, "{name}: the golden reads back to the record");
        states.insert(value.state.as_str());
        sources.insert(value.source.as_str());
        triggers.extend(value.invalidated_by.iter().map(|trigger| trigger.as_str()));
    }
    assert_eq!(
        states,
        InstanceCapabilityState::ALL
            .iter()
            .map(|state| state.as_str())
            .collect::<BTreeSet<_>>(),
        "every state is in a golden"
    );
    assert_eq!(
        sources,
        InstanceEvidenceSource::ALL
            .iter()
            .map(|source| source.as_str())
            .collect::<BTreeSet<_>>(),
        "every source is in a golden"
    );
    assert_eq!(
        triggers,
        InstanceInvalidation::ALL
            .iter()
            .map(|trigger| trigger.as_str())
            .collect::<BTreeSet<_>>(),
        "every trigger is in a golden"
    );
}

#[test]
fn the_broker_record_is_its_canonical_cbor_golden_both_ways() {
    let golden = golden("broker");
    for (name, value) in &broker_cases() {
        let wire = hex::decode(
            golden["records"][*name]["cbor"]
                .as_str()
                .expect("a hexadecimal text"),
        )
        .expect("hexadecimal");
        assert_eq!(
            kr_cbor::to_canonical_vec(value).expect("encodes"),
            wire,
            "{name}: the record encodes to its golden"
        );
        let read: InstanceCapabilityRecord =
            kr_cbor::from_canonical_slice(&wire, &Limits::DEFAULT).expect("the golden decodes");
        assert_eq!(&read, value, "{name}: the golden decodes to the record");
    }
}

#[test]
fn the_broker_record_refuses_a_member_and_a_value_it_does_not_name() {
    let golden = golden("broker");
    let entry = golden["records"]["a-qualified-available"]["json"].clone();
    let mut member = entry.clone();
    member["unexpected"] = Value::Bool(true);
    let refusal = serde_json::from_value::<InstanceCapabilityRecord>(member)
        .expect_err("an unknown member is refused");
    assert!(refusal.to_string().contains("unknown field"), "{refusal}");
    for place in ["state", "source"] {
        let mut value = entry.clone();
        value[place] = Value::String("not_a_value".to_owned());
        let refusal = serde_json::from_value::<InstanceCapabilityRecord>(value)
            .expect_err("an unknown value is refused");
        assert!(
            refusal.to_string().contains("unknown variant"),
            "{place}: {refusal}"
        );
    }
    let mut trigger = entry;
    trigger["invalidated_by"] = Value::Array(vec![Value::String("schema_changed".to_owned())]);
    let refusal = serde_json::from_value::<InstanceCapabilityRecord>(trigger)
        .expect_err("a trigger the broker does not name is refused");
    assert!(refusal.to_string().contains("unknown variant"), "{refusal}");
}

#[test]
fn the_desktop_record_is_its_json_golden_both_ways() {
    let golden = golden("desktop");
    let cases = desktop_cases();
    assert_eq!(
        cases
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>(),
        golden_names(&golden),
        "the golden holds the cases the test builds, and no other"
    );
    let mut states = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut triggers = BTreeSet::new();
    for (name, value) in &cases {
        let entry = &golden["records"][*name]["json"];
        let written = serde_json::to_value(value).expect("serialises");
        assert_eq!(
            &written, entry,
            "{name}: the record serialises to its golden"
        );
        // A sentence that is read is not one this build composed, so the record read back is
        // equal to the record that was written and read again, and it writes the golden again.
        let read: CapabilityRecord =
            serde_json::from_value(entry.clone()).expect("the golden reads");
        let written_and_read: CapabilityRecord =
            serde_json::from_value(written).expect("the record reads");
        assert_eq!(
            read, written_and_read,
            "{name}: the golden reads back to the record"
        );
        assert_eq!(
            members(&read),
            members(value),
            "{name}: every member the golden reads is the member the case built"
        );
        assert_eq!(
            sentences(&read).len(),
            sentences(value).len(),
            "{name}: the sentences are where the case built them"
        );
        assert!(
            sentences(value)
                .iter()
                .all(|sentence| sentence.composed_here()),
            "{name}: the case composed its sentences"
        );
        assert!(
            sentences(&read)
                .iter()
                .all(|sentence| !sentence.composed_here()),
            "{name}: a sentence the golden reads was not composed here"
        );
        assert_eq!(
            &serde_json::to_value(&read).expect("serialises"),
            entry,
            "{name}: and the record it reads writes the golden again"
        );
        states.insert(value.state.as_str());
        sources.insert(value.evidence_source.as_str());
        triggers.extend(value.invalidation.iter().map(|trigger| trigger.as_str()));
    }
    assert_eq!(
        states,
        BTreeSet::from([
            "qualified_available",
            "missing_installation",
            "permission_required",
            "incompatible",
            "temporarily_unavailable",
            "not_tested",
        ]),
        "every state is in a golden"
    );
    assert_eq!(
        sources,
        BTreeSet::from([
            "disclosed_probe",
            "platform_query",
            "signed_compatibility_record",
            "not_probed",
        ]),
        "every source is in a golden"
    );
    assert_eq!(
        triggers,
        BTreeSet::from([
            "binary_identity",
            "binding_identity",
            "package_schema",
            "os_permission",
            "desktop_generation",
            "worker_profile",
        ]),
        "every trigger is in a golden"
    );
}

#[test]
fn the_desktop_record_is_its_canonical_cbor_golden_both_ways() {
    let golden = golden("desktop");
    for (name, value) in &desktop_cases() {
        let wire = hex::decode(
            golden["records"][*name]["cbor"]
                .as_str()
                .expect("a hexadecimal text"),
        )
        .expect("hexadecimal");
        assert_eq!(
            kr_cbor::to_canonical_vec(value).expect("encodes"),
            wire,
            "{name}: the record encodes to its golden"
        );
        let read: CapabilityRecord =
            kr_cbor::from_canonical_slice(&wire, &Limits::DEFAULT).expect("the golden decodes");
        assert_eq!(
            kr_cbor::to_canonical_vec(&read).expect("encodes"),
            wire,
            "{name}: the record the golden decodes to encodes to the golden again"
        );
        assert_eq!(
            read.invalidation, value.invalidation,
            "{name}: the triggers keep the order they were written in"
        );
        assert_eq!(
            members(&read),
            members(value),
            "{name}: every member the golden decodes is the member the case built"
        );
        assert_eq!(
            sentences(&read).len(),
            sentences(value).len(),
            "{name}: the sentences are where the case built them"
        );
        assert!(
            sentences(value)
                .iter()
                .all(|sentence| sentence.composed_here()),
            "{name}: the case composed its sentences"
        );
        assert!(
            sentences(&read)
                .iter()
                .all(|sentence| !sentence.composed_here()),
            "{name}: a sentence the golden decodes was not composed here"
        );
    }
}

#[test]
fn the_desktop_record_refuses_a_member_and_a_value_it_does_not_name() {
    let golden = golden("desktop");
    let entry = golden["records"]["a-qualified-available"]["json"].clone();
    let mut member = entry.clone();
    member["unexpected"] = Value::Bool(true);
    let refusal = serde_json::from_value::<CapabilityRecord>(member)
        .expect_err("an unknown member is refused");
    assert!(refusal.to_string().contains("unknown field"), "{refusal}");
    for place in ["state", "evidence_source"] {
        let mut value = entry.clone();
        value[place] = Value::String("not_a_value".to_owned());
        let refusal = serde_json::from_value::<CapabilityRecord>(value)
            .expect_err("an unknown value is refused");
        assert!(
            refusal.to_string().contains("unknown variant"),
            "{place}: {refusal}"
        );
    }
    let mut trigger = entry;
    trigger["invalidation"] = Value::Array(vec![Value::String("schema_changed".to_owned())]);
    let refusal = serde_json::from_value::<CapabilityRecord>(trigger)
        .expect_err("a trigger the desktop does not name is refused");
    assert!(refusal.to_string().contains("unknown variant"), "{refusal}");
}
