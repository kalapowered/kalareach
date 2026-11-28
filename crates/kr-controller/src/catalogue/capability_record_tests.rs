//! The capability records the catalogue builds, pinned as they leave: the SDK's two writers and the
//! catalogue wire's three builders (a current index's signed qualification in each state a
//! publisher may claim, the arm that refuses a qualification this host will not read, a package
//! nothing has qualified, and the answer built from the installation alone). The goldens are in `fixtures/capability-record/producers.json`.

use std::path::PathBuf;

use kr_plugin_catalogue::Installation;
use kr_plugin_catalogue::ceiling::InstallationGrant;
use kr_plugin_catalogue::evidence::{capability_id, from_qualification, untested};
use kr_plugin_catalogue::repository::{CapabilityCeiling, EnrolmentKey, RepositoryId};
use kr_plugin_sdk::capability::{CapabilityState, EvidenceSource, PluginCapability};
use kr_plugin_sdk::catalogue::{IndexEntry, QualificationResult};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::example::example_manifest;
use kr_plugin_sdk::text::{Label, Summary};
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::ids::{CapabilityRevision, EnvironmentId};
use kr_protocol::scalars::{TimestampMs, Uuid};
use serde_json::Value;

use super::{evidence, fallback_evidence};

const FIXED: u64 = 1_760_000_000_000;

fn golden(name: &str) -> (Value, Vec<u8>) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/capability-record/producers.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let file: Value = serde_json::from_str(&text).expect("the producers' goldens parse");
    let entry = &file["records"][name];
    let wire = entry["cbor"]
        .as_str()
        .unwrap_or_else(|| panic!("no golden {name}"));
    let bytes = (0..wire.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&wire[at..at + 2], 16).expect("hexadecimal"))
        .collect();
    (entry["json"].clone(), bytes)
}

fn entry() -> IndexEntry {
    IndexEntry::from_manifest(&example_manifest(), PayloadDigest::of(b"manifest"), 4_096)
}

/// An installation that asks for one capability, as the example package's first.
fn installation(entry: &IndexEntry) -> Installation {
    let manifest = example_manifest();
    Installation {
        plugin_id: manifest.plugin_id(),
        publisher_id: manifest.publisher_id.clone(),
        plugin_name: manifest.plugin_name.clone(),
        version: manifest.version.clone(),
        package_digest: entry.manifest_digest,
        enrolment: EnrolmentKey::generate().expect("a key"),
        repository: RepositoryId::new("official").expect("an identifier"),
        environment_id: EnvironmentId::new(Uuid::NIL),
        enabled: false,
        pinned: false,
        grant: InstallationGrant::none(),
        requested: vec![manifest.capabilities[0].clone()],
        payloads: Vec::new(),
        ceiling: CapabilityCeiling::default_ceiling(),
    }
}

fn qualification(capability: PluginCapability) -> QualificationResult {
    QualificationResult {
        capability_id: capability_id(capability).expect("an identifier"),
        capability_version: PackageVersion::parse("1.0.0").expect("a version"),
        subject: Label::new("ExternalApp 1.4").expect("a label"),
        state: CapabilityState::VersionQualified,
        source: EvidenceSource::SignedRecord,
        profile_digest: PayloadDigest::of(b"profile"),
        statement: Summary::new("Qualified against ExternalApp 1.4").expect("a statement"),
    }
}

/// A signed qualification of one capability in a state a publisher may claim: any but available.
fn qualification_in(capability: PluginCapability, state: CapabilityState) -> QualificationResult {
    QualificationResult {
        state,
        ..qualification(capability)
    }
}

/// The five states, beside the version-qualified one the first record holds, that a signed
/// qualification may name, each with the golden of the record the catalogue writes for it.
const OTHER_SIGNED_STATES: [(&str, CapabilityState); 5] = [
    (
        "catalogue-signed-missing-installation",
        CapabilityState::MissingInstallation,
    ),
    (
        "catalogue-signed-permission-required",
        CapabilityState::PermissionRequired,
    ),
    (
        "catalogue-signed-incompatible",
        CapabilityState::Incompatible,
    ),
    (
        "catalogue-signed-temporarily-unavailable",
        CapabilityState::TemporarilyUnavailable,
    ),
    ("catalogue-signed-not-tested", CapabilityState::NotTested),
];

fn unrequested(installation: &Installation) -> PluginCapability {
    PluginCapability::ALL
        .iter()
        .copied()
        .find(|capability| {
            !installation
                .requested
                .iter()
                .any(|request| request.capability == *capability)
        })
        .expect("a capability the installation does not request")
}

#[test]
fn the_sdk_records_the_catalogue_builds_are_pinned() {
    let entry = entry();
    let installation = installation(&entry);
    let requested = installation.requested[0].capability;
    let now = TimestampMs::new(FIXED);
    let signed = from_qualification(
        &entry,
        &installation,
        &qualification(requested),
        CapabilityRevision::new(4),
        now,
    )
    .expect("a readable qualification");
    let none = untested(&installation, requested, CapabilityRevision::new(4), now)
        .expect("an untested capability");
    for (name, record) in [
        ("sdk-signed-qualification", &signed),
        ("sdk-untested", &none),
    ] {
        let (json, wire) = golden(name);
        assert_eq!(
            serde_json::to_value(record).expect("serialises"),
            json,
            "{name}: the record serialises to its golden"
        );
        assert_eq!(
            kr_cbor::to_canonical_vec(record).expect("encodes"),
            wire,
            "{name}: and encodes to its canonical bytes"
        );
    }
}

#[test]
fn the_catalogue_wire_records_of_a_current_index_are_pinned() {
    let mut entry = entry();
    let installation = installation(&entry);
    let requested = installation.requested[0].capability;
    entry.qualification = vec![
        qualification(requested),
        qualification(unrequested(&installation)),
    ];
    entry.qualification.extend(
        OTHER_SIGNED_STATES
            .iter()
            .map(|(_, state)| qualification_in(requested, *state)),
    );
    let mut records = evidence(&entry, &installation, 4).expect("the evidence");
    assert_eq!(
        records.len(),
        2 + OTHER_SIGNED_STATES.len(),
        "the signed record, the refused claim and one record for each other state"
    );
    for (name, record) in [
        "catalogue-signed-qualification",
        "catalogue-refused-qualification",
    ]
    .into_iter()
    .chain(OTHER_SIGNED_STATES.iter().map(|(name, _)| *name))
    .zip(records.iter_mut())
    {
        assert_ne!(
            record.observed_at_ms,
            TimestampMs::new(0),
            "{name}: read from the clock"
        );
        record.observed_at_ms = TimestampMs::new(FIXED);
        let (json, wire) = golden(name);
        assert_eq!(
            serde_json::to_value(&*record).expect("serialises"),
            json,
            "{name}: the record serialises to its golden"
        );
        assert_eq!(
            kr_cbor::to_canonical_vec(&*record).expect("encodes"),
            wire,
            "{name}: and encodes to its canonical bytes"
        );
    }
}

#[test]
fn the_catalogue_wire_record_of_an_unqualified_capability_is_pinned() {
    let entry = entry();
    let installation = installation(&entry);
    let mut records = evidence(&entry, &installation, 4).expect("the evidence");
    assert_eq!(
        records.len(),
        1,
        "one record for the one capability asked for"
    );
    assert_ne!(
        records[0].observed_at_ms,
        TimestampMs::new(0),
        "read from the clock"
    );
    records[0].observed_at_ms = TimestampMs::new(FIXED);
    let (json, wire) = golden("catalogue-untested");
    assert_eq!(
        serde_json::to_value(&records[0]).expect("serialises"),
        json,
        "the record serialises to its golden"
    );
    assert_eq!(
        kr_cbor::to_canonical_vec(&records[0]).expect("encodes"),
        wire,
        "and encodes to its canonical bytes"
    );
}

#[test]
fn the_catalogue_wire_record_built_from_the_installation_alone_is_pinned() {
    let installation = installation(&entry());
    let mut records = fallback_evidence(&installation, 4).expect("the evidence");
    assert_eq!(
        records.len(),
        1,
        "one record for the one capability asked for"
    );
    assert_eq!(
        records[0].invalidated_by,
        Vec::new(),
        "the fallback names nothing that makes it stale"
    );
    assert_ne!(
        records[0].observed_at_ms,
        TimestampMs::new(0),
        "read from the clock"
    );
    records[0].observed_at_ms = TimestampMs::new(FIXED);
    let (json, wire) = golden("catalogue-fallback");
    assert_eq!(
        serde_json::to_value(&records[0]).expect("serialises"),
        json,
        "the record serialises to its golden"
    );
    assert_eq!(
        kr_cbor::to_canonical_vec(&records[0]).expect("encodes"),
        wire,
        "and encodes to its canonical bytes"
    );
}
