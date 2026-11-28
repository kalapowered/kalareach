//! Goldens of the plugin SDK's capability evidence record.
//!
//! The SDK's `CapabilityEvidence` is the fourth spelling of the capability record. It is pinned in
//! `fixtures/capability-record/sdk.json` as JSON and as canonical CBOR, beside the three shapes in
//! `kr-protocol`'s own test: a record serialises to its golden, the golden reads back to the
//! record, and a member or a value the shape does not name is refused. This crate holds the test
//! because it is the one that depends on both the SDK and the CBOR codec.

use std::collections::BTreeSet;
use std::path::PathBuf;

use kr_cbor::Limits;
use kr_plugin_sdk::capability::{
    CapabilityEvidence, CapabilityState, EvidenceSource, EvidenceSubject, InvalidationTrigger,
    SubjectIdentity,
};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::{PluginId, PublisherId};
use kr_plugin_sdk::text::{DisabledReason, Label};
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::ids::{CapabilityId, CapabilityRevision, EnvironmentId};
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, Uuid};
use serde_json::Value;

fn golden() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/capability-record/sdk.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

fn cases() -> Vec<(&'static str, CapabilityEvidence)> {
    use CapabilityState as S;
    use EvidenceSource as E;
    use InvalidationTrigger as T;
    let record = |state: S, source: E, triggers: &[T], reason: Option<&str>| CapabilityEvidence {
        capability_id: CapabilityId::new("plugin.terminal.stream/1").expect("an identifier"),
        capability_version: PackageVersion::parse("1.2.0").expect("a version"),
        subject: EvidenceSubject {
            environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
            application: Nullable(None),
            terminal: Nullable(None),
            desktop_generation: Nullable(None),
        },
        identity: SubjectIdentity {
            binary_digest: Nullable(None),
            schema_version: Nullable(None),
            plugin_id: Nullable(None),
            package_digest: Nullable(None),
            publisher_id: Nullable(None),
            profile_digest: Nullable(None),
            binding_revision: Nullable(None),
        },
        revision: CapabilityRevision::new(3),
        state,
        source,
        invalidated_by: triggers.iter().copied().collect::<CanonicalSet<_>>(),
        disabled_reason: Nullable(reason.map(|text| DisabledReason::new(text).expect("a reason"))),
        observed_at: TimestampMs::new(1_760_000_000_000),
    };
    let mut signed = record(
        S::VersionQualified,
        E::SignedRecord,
        &[T::ProfileChanged, T::BindingChanged, T::SchemaChanged],
        Some("this release was qualified against it, and this host has not been checked"),
    );
    signed.identity.profile_digest = Nullable(Some(PayloadDigest::of(b"profile")));
    signed.identity.package_digest = Nullable(Some(PayloadDigest::of(b"manifest")));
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
    populated.subject.application = Nullable(Some(Label::new("Codex 1.4").expect("a label")));
    populated.subject.terminal = Nullable(Some(Label::new("zsh").expect("a label")));
    populated.subject.desktop_generation = Nullable(Some(Label::new("7").expect("a label")));
    populated.identity = SubjectIdentity {
        binary_digest: Nullable(Some(PayloadDigest::of(b"binary"))),
        schema_version: Nullable(Some(PackageVersion::parse("2.1.278").expect("a version"))),
        plugin_id: Nullable(Some(
            PluginId::new("kalareach/claude-code").expect("a plugin"),
        )),
        package_digest: Nullable(Some(PayloadDigest::of(b"manifest"))),
        publisher_id: Nullable(Some(PublisherId::new("kalareach").expect("a publisher"))),
        profile_digest: Nullable(Some(PayloadDigest::of(b"profile"))),
        binding_revision: Nullable(Some(CapabilityRevision::new(8))),
    };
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
            "f-not-tested",
            record(
                S::NotTested,
                E::PackageDeclaration,
                &[T::BindingChanged, T::SchemaChanged],
                Some("plugin.terminal.stream has not been tested against this environment"),
            ),
        ),
        ("g-populated", populated),
    ]
}

#[test]
fn the_sdk_evidence_is_its_json_golden_both_ways() {
    let golden = golden();
    let cases = cases();
    assert_eq!(
        cases
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>(),
        golden["records"]
            .as_object()
            .expect("a records object")
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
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
        let read: CapabilityEvidence =
            serde_json::from_value(entry.clone()).expect("the golden reads");
        assert_eq!(&read, value, "{name}: the golden reads back to the record");
        states.insert(written["state"].as_str().expect("a state").to_owned());
        sources.insert(written["source"].as_str().expect("a source").to_owned());
        for trigger in written["invalidated_by"].as_array().expect("triggers") {
            triggers.insert(trigger.as_str().expect("a trigger").to_owned());
        }
    }
    let strings = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(
        states,
        strings(&[
            "qualified_available",
            "version_qualified",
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
        strings(&[
            "host_probe",
            "live_binding",
            "signed_record",
            "package_declaration",
        ]),
        "every source is in a golden"
    );
    assert_eq!(
        triggers,
        strings(&[
            "binary_changed",
            "binding_changed",
            "schema_changed",
            "os_permission_changed",
            "desktop_generation_changed",
            "profile_changed",
        ]),
        "every trigger is in a golden"
    );
}

#[test]
fn the_sdk_evidence_is_its_canonical_cbor_golden_both_ways() {
    let golden = golden();
    for (name, value) in &cases() {
        let wire = from_hex(
            golden["records"][*name]["cbor"]
                .as_str()
                .expect("a hexadecimal text"),
        );
        assert_eq!(
            kr_cbor::to_canonical_vec(value).expect("encodes"),
            wire,
            "{name}: the record encodes to its golden"
        );
        let read: CapabilityEvidence =
            kr_cbor::from_canonical_slice(&wire, &Limits::DEFAULT).expect("the golden decodes");
        assert_eq!(&read, value, "{name}: the golden decodes to the record");
    }
}

#[test]
fn the_sdk_evidence_refuses_a_member_and_a_value_it_does_not_name() {
    let golden = golden();
    let entry = golden["records"]["a-qualified-available"]["json"].clone();
    let mut member = entry.clone();
    member["unexpected"] = Value::Bool(true);
    let refusal = serde_json::from_value::<CapabilityEvidence>(member)
        .expect_err("an unknown member is refused");
    assert!(refusal.to_string().contains("unknown field"), "{refusal}");
    for place in ["state", "source"] {
        let mut value = entry.clone();
        value[place] = Value::String("not_a_value".to_owned());
        let refusal = serde_json::from_value::<CapabilityEvidence>(value)
            .expect_err("an unknown value is refused");
        assert!(
            refusal.to_string().contains("unknown variant"),
            "{place}: {refusal}"
        );
    }
    let mut trigger = entry;
    trigger["invalidated_by"] = Value::Array(vec![Value::String("worker_profile".to_owned())]);
    let refusal = serde_json::from_value::<CapabilityEvidence>(trigger)
        .expect_err("a trigger the SDK does not name is refused");
    assert!(refusal.to_string().contains("unknown variant"), "{refusal}");
}
