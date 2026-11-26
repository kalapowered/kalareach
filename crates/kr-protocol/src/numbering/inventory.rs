//! The inventory of the protocol's numbered fields.
//!
//! A field is numbered when its type is one of the protocol's counter types, or when it is a plain
//! integer whose name says it counts or orders something (`revision`, `cursor`, `sequence`, and so
//! on). Every such field is a place where a host may give a reader a number, and each has to be
//! given a class by a person: the tool that turns the number back when a reader sends it (an
//! offset, an equality token or a log), or the reason the number is kept as it is, or what is not
//! yet known about it and which numbering work finds out.
//!
//! The list of fields is read from the generated schema, so a new numbered field fails the case
//! that holds this table to the schema until a row names it. Only tests read the table.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::Domain;

/// The numbering work that builds the tool for a field, or, for [`Owner::Open`], none: no work is
/// assigned the field yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// Item revisions and tokens.
    ItemRevisions,
    /// Change-set versions, reviews and the stored version fields.
    ChangeSetVersions,
    /// The attention change log and the log views.
    ChangeLog,
    /// The worker's numbering: output positions, ordinals and counters.
    WorkerNumbering,
    /// Not assigned to any work yet.
    Open,
}

/// What a change-set version field is, so that the door that turns it back knows what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionForm {
    /// A number a request carries, which the host turns back from the device's numbers.
    Input,
    /// The version's own number in a record that describes that version.
    Own,
    /// The number a request carried, in the answer to it.
    Echo,
    /// The current or acknowledged version of a review's subject, in the caller's numbers.
    Review,
    /// A version a record stores that may be absent.
    NullableStored,
    /// A version a record always stores.
    RequiredStored,
}

/// What is done with a numbered field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// An ordered number: a keyed offset that is added to the sequence's own positions.
    Offset(Domain),
    /// A number that is only compared: an equality token.
    Token(Domain),
    /// A number of a log recorded out of date order: the log's own ranks.
    Log,
    /// A version of a change set, with its form.
    Version(VersionForm),
    /// A number that is kept as it is, with why that holds and who can read it.
    Kept {
        /// Why no session date reaches the number.
        reason: &'static str,
        /// Who can read it, from the method table and the places that use the type.
        readers: &'static str,
    },
    /// A number whose class is not known yet, with what is not known.
    Pending(&'static str),
}

/// One class and the fields that have it.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    /// What is done with every field of the group.
    pub class: Class,
    /// The work that builds it, or none for a number that is kept.
    pub owner: Option<Owner>,
    /// The fields, each as `Type.member`, with the members of a nested object after the type.
    pub fields: &'static [&'static str],
}

/// A place in the host's code, outside the generated schema, that keeps or compares a number.
#[derive(Clone, Copy, Debug)]
pub struct Site {
    /// The file, relative to the workspace.
    pub file: &'static str,
    /// Text the file holds at the place.
    pub needle: &'static str,
    /// What is done with the number there.
    pub class: Class,
    /// The work that builds it.
    pub owner: Owner,
    /// What the place does.
    pub note: &'static str,
}

/// The pattern the schema gives every counter, which is how a numbered type is found.
pub const COUNTER_PATTERN: &str = "^(0|[1-9][0-9]*)$";

/// The types that are counters and are numbered: every field of these types has a row.
pub const NUMBERED_TYPES: &[&str] = &[
    "AgentBindingRevision",
    "AttachmentOrdinal",
    "AuthorityRevision",
    "BackupGeneration",
    "BackupWriterRevision",
    "BootEpoch",
    "CapabilityRevision",
    "ChangeSetVersion",
    "ClockEpoch",
    "ControllerGeneration",
    "CwdRevision",
    "DeviceKeyRevision",
    "DisplayNumber",
    "DraftRevision",
    "EditorBufferRevision",
    "EventSequence",
    "GatewayConnectionId",
    "GeometryEpoch",
    "InputLeaseEpoch",
    "InputSequence",
    "MethodTableVersion",
    "OrganisationPolicyRevision",
    "PairingEventSequence",
    "PairingSequence",
    "PolicyKeyRevision",
    "PromptGeneration",
    "PushSenderRevision",
    "QuestionRevision",
    "ReaderRevision",
    "RelayLeaseRevision",
    "RelayReceiptSequence",
    "RelayRegistrationRevision",
    "RepositoryGeneration",
    "RequestId",
    "SessionEpoch",
    "SourceGeneration",
    "StreamCursor",
    "SyncKeyEpoch",
    "SyncKeyRecordRevision",
];

/// The counter types that are set aside, with why: a field of one is listed only when its name is
/// one of [`PLAIN_NAME_PARTS`] or it is in [`NAMED_PLAIN_FIELDS`].
pub const NOT_COUNTERS: &[(&str, &str)] = &[
    (
        "U64",
        "the plain integer: most of its fields are sizes, limits and counts of things",
    ),
    ("TimestampMs", "a date, which says when and not how many"),
    ("DurationMs", "a span, which says how long and not how many"),
];

/// Records whose members are numbers: every field of one of these types has a row too.
pub const COMPOSITES: &[&str] = &["VersionRef"];

/// A plain integer field whose name holds one of these says it counts or orders something.
pub const PLAIN_NAME_PARTS: &[&str] = &[
    "revision",
    "version",
    "generation",
    "sequence",
    "cursor",
    "epoch",
    "ordinal",
    "offset",
    "index",
];

/// Plain integer fields that count something and have none of those names in theirs.
pub const NAMED_PLAIN_FIELDS: &[&str] = &["AgentSnapshotEntry.omitted_text_bytes"];

/// The sites that are not fields of the schema.
pub const SITES: &[Site] = &[];

/// The table: one row group for each class.
pub const TABLE: &[Group] = &[];

/// Returns the group that holds `field`, when one does.
#[must_use]
pub fn group_of(field: &str) -> Option<&'static Group> {
    TABLE.iter().find(|group| group.fields.contains(&field))
}

/// Returns the name of every schema definition that is a counter.
#[must_use]
pub fn counter_types(schema: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    if let Some(Value::Object(definitions)) = schema.get("$defs") {
        for (name, definition) in definitions {
            if definition.get("pattern").and_then(Value::as_str) == Some(COUNTER_PATTERN) {
                found.insert(name.clone());
            }
        }
    }
    found
}

/// Returns every numbered field of the schema as `Type.member`, with the numbered types it holds.
///
/// A field is found through a reference, an optional value, a list or a map. The members of a
/// nested object come after the member that holds it, and the variants of an enum are the
/// enum's own.
#[must_use]
pub fn numbered_fields(schema: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut found = BTreeMap::new();
    if let Some(Value::Object(definitions)) = schema.get("$defs") {
        for (name, definition) in definitions {
            collect(definition, name, &mut Vec::new(), &mut found);
        }
    }
    found
}

fn types_of(schema: &Value, found: &mut BTreeSet<String>) {
    let Value::Object(map) = schema else {
        return;
    };
    if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
        if let Some(name) = reference.rsplit('/').next() {
            found.insert(name.to_owned());
        }
    }
    if map.get("pattern").and_then(Value::as_str) == Some(COUNTER_PATTERN) {
        found.insert("U64".to_owned());
    }
    for key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
        if let Some(Value::Array(items)) = map.get(key) {
            for item in items {
                types_of(item, found);
            }
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(item) = map.get(key) {
            types_of(item, found);
        }
    }
}

fn collect(
    node: &Value,
    owner: &str,
    path: &mut Vec<String>,
    found: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match node {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get("properties") {
                for (member, schema) in properties {
                    let mut types = BTreeSet::new();
                    types_of(schema, &mut types);
                    let mut field = owner.to_owned();
                    for step in path.iter() {
                        field.push('.');
                        field.push_str(step);
                    }
                    field.push('.');
                    field.push_str(member);
                    let by_type = types.iter().any(|name| {
                        NUMBERED_TYPES.contains(&name.as_str())
                            || COMPOSITES.contains(&name.as_str())
                    });
                    let lower = member.to_ascii_lowercase();
                    let by_name = types.contains("U64")
                        && (PLAIN_NAME_PARTS.iter().any(|part| lower.contains(part))
                            || NAMED_PLAIN_FIELDS.contains(&field.as_str()));
                    if by_type || by_name {
                        found.entry(field).or_default().extend(types);
                    }
                }
            }
            for (key, value) in map {
                match key.as_str() {
                    "properties" => {
                        if let Value::Object(properties) = value {
                            for (member, schema) in properties {
                                path.push(member.clone());
                                collect(schema, owner, path, found);
                                path.pop();
                            }
                        }
                    }
                    "$defs" => {}
                    _ => collect(value, owner, path, found),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, owner, path, found);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;
    use crate::schema::protocol_schema;

    fn rows() -> Vec<(&'static str, &'static Group)> {
        TABLE
            .iter()
            .flat_map(|group| group.fields.iter().map(move |field| (*field, group)))
            .collect()
    }

    /// KR-REQ-10.49: every counter type of the schema is either a numbered type or set aside with
    /// a reason, so a new counter type is not left out of the inventory by not being named.
    #[test]
    fn every_counter_type_is_numbered_or_set_aside() {
        let listed: BTreeSet<String> = NUMBERED_TYPES
            .iter()
            .copied()
            .chain(NOT_COUNTERS.iter().map(|(name, _)| *name))
            .map(str::to_owned)
            .collect();
        let found = counter_types(&protocol_schema());
        let unlisted: Vec<_> = found.difference(&listed).collect();
        let stale: Vec<_> = listed.difference(&found).collect();
        assert!(
            unlisted.is_empty() && stale.is_empty(),
            "counter types in neither list: {unlisted:?}; listed and not in the schema: {stale:?}"
        );
    }

    /// KR-REQ-10.49: the table's fields are the schema's numbered fields, each in one row group:
    /// a new numbered field fails here until a person gives it a class, and a field that went
    /// leaves a row that fails here until it is removed.
    #[test]
    fn the_table_names_every_numbered_field_once() {
        let found = numbered_fields(&protocol_schema());
        let rows = rows();
        let named: BTreeSet<&str> = rows.iter().map(|(field, _)| *field).collect();
        let without_row: Vec<_> = found
            .keys()
            .filter(|field| !named.contains(field.as_str()))
            .collect();
        let without_field: Vec<_> = named
            .iter()
            .filter(|field| !found.contains_key(**field))
            .collect();
        assert!(
            without_row.is_empty(),
            "numbered fields without a row: {without_row:?}"
        );
        assert!(
            without_field.is_empty(),
            "rows without a numbered field: {without_field:?}"
        );
        assert_eq!(
            named.len(),
            rows.len(),
            "a field is in two rows or twice in one"
        );
        assert!(TABLE.iter().all(|group| !group.fields.is_empty()));
    }

    /// Every row says what it is: a number that is kept gives its reason and its readers, a number
    /// that is not known yet says what is not known and which work finds out, and a number that
    /// gets a tool has the work that builds it.
    #[test]
    fn every_row_says_what_it_is() {
        for group in TABLE {
            match group.class {
                Class::Kept { reason, readers } => {
                    assert!(group.owner.is_none(), "a kept number has no builder");
                    assert!(
                        !reason.is_empty() && !readers.is_empty(),
                        "{:?}",
                        group.fields
                    );
                }
                Class::Pending(unknown) => {
                    assert!(group.owner.is_some(), "{:?} names no owner", group.fields);
                    assert!(!unknown.is_empty(), "{:?}", group.fields);
                }
                Class::Offset(_) | Class::Token(_) | Class::Log | Class::Version(_) => {
                    assert!(
                        matches!(group.owner, Some(owner) if owner != Owner::Open),
                        "{:?} names no owner that builds it",
                        group.fields
                    );
                }
            }
        }
    }

    /// KR-REQ-10.49: every change-set version field, and every field that holds a version
    /// reference, carries one of the version forms, and nothing else carries one.
    #[test]
    fn every_change_set_version_field_carries_its_form() {
        let found = numbered_fields(&protocol_schema());
        let versioned: BTreeSet<&str> = found
            .iter()
            .filter(|(_, types)| types.contains("ChangeSetVersion") || types.contains("VersionRef"))
            .map(|(field, _)| field.as_str())
            .collect();
        let with_form: BTreeSet<&str> = rows()
            .into_iter()
            .filter(|(_, group)| matches!(group.class, Class::Version(_)))
            .map(|(field, _)| field)
            .collect();
        // A review's versions are plain integers, and carry the form of a review.
        let reviews: BTreeSet<&str> = rows()
            .into_iter()
            .filter(|(_, group)| matches!(group.class, Class::Version(VersionForm::Review)))
            .map(|(field, _)| field)
            .collect();
        let expected: BTreeSet<&str> = versioned
            .iter()
            .copied()
            .chain(reviews.iter().copied())
            .chain(["ReviewAcknowledgeParams.version"])
            .collect();
        assert_eq!(with_form, expected);
        assert!(!versioned.is_empty());
    }

    /// KR-REQ-10.49: every site of the binding and capability revisions is in the inventory
    /// as an equality token, and so are the daemon's places that keep and compare the device's own
    /// numbers for a draft; a site the host's code no longer holds fails here.
    #[test]
    fn every_binding_and_capability_revision_site_is_a_token() {
        let found = numbered_fields(&protocol_schema());
        for (field, types) in &found {
            let class = group_of(field).map(|group| group.class);
            if types.contains("AgentBindingRevision") {
                assert_eq!(class, Some(Class::Token(Domain::Binding)), "{field}");
            }
            if types.contains("CapabilityRevision")
                && field.as_str() != "PluginCapabilityEvidence.revision"
            {
                assert_eq!(class, Some(Class::Token(Domain::Capability)), "{field}");
            }
        }
        for field in [
            "AgentBindingState.binding_revision",
            "AgentSnapshotEntry.binding_revision",
            "AgentMutationTarget.binding_revision",
            "AgentMutationResult.binding_revision",
            "AgentResourceEvent.binding_revision",
            "QuestionSource.agent_binding_revision",
            "ActionTarget.agent_binding_revision",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Token(Domain::Binding)),
                "{field}"
            );
        }
        assert!(
            matches!(
                group_of("PluginCapabilityEvidence.revision").map(|group| group.class),
                Some(Class::Kept { .. })
            ),
            "an installation's evidence revision is environment state"
        );
        assert!(
            SITES
                .iter()
                .any(|site| site.file.starts_with("crates/kr-transfer/")),
            "the daemon's draft store is a site"
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for site in SITES {
            let text = std::fs::read_to_string(root.join(site.file))
                .unwrap_or_else(|error| panic!("{}: {error}", site.file));
            assert!(
                text.contains(site.needle),
                "{} no longer holds {:?}",
                site.file,
                site.needle
            );
            assert_eq!(site.class, Class::Token(Domain::Binding), "{}", site.file);
        }
    }

    /// KR-REQ-10.49: the broker's resource snapshot `cursor`, the stream's `sequence` and
    /// its `parent_sequence` are three members of one domain, so a view that installs the snapshot
    /// and applies the events above its cursor sees one offset in all three.
    #[test]
    fn the_resource_snapshot_and_its_stream_share_one_domain() {
        for field in [
            "AgentResourceSnapshot.cursor",
            "AgentResourceEvent.sequence",
            "AgentResourceEvent.parent_sequence",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Offset(Domain::ResourceSequence)),
                "{field}"
            );
        }
    }
}
