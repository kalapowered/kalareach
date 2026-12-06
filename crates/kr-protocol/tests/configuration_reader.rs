//! A configuration document one version ahead of the one this build writes, as the release after
//! this one writes it.
//!
//! This build reads the next version of the document without writing it, so that a host rolled
//! back to this build keeps working: a document at that version that holds nothing this build
//! lacks is the document this build writes, and one that holds a ceiling this build lacks is
//! refused whole. The golden files in `fixtures/configuration/` are the document as the later
//! release writes it, with each new ceiling set; they pin the names of the new ceilings, which the
//! stored-format lock does not (it holds the version number alone). The later release's writer
//! has to write them byte for byte.
//!
//! This build writes version 6, where the platform proxy switch arrived (`version-6-limits.json`
//! and `version-6-description-budgets.json`, which this build writes byte for byte, and
//! `version-6.json`, the document with neither), and reads through version 7 (`version-7.json`).
//! The version-5 fixtures are the documents the release before wrote, and the version-4 fixtures
//! the one before that; this build reads them as version 6. A ceiling that no release has yet is
//! pinned by a name no release uses.

use std::path::PathBuf;

use kr_protocol::desktop::SleepInhibitionSetting;
use kr_protocol::hostinfo::configuration::{
    self, Change, ConfigurationDocument, ConfiguredLimits, DocumentState, Loaded,
};
use kr_protocol::scalars::Nullable;
use serde_json::Value;

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/configuration")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn load(text: &str) -> Loaded {
    configuration::load(Some(text.as_bytes()))
}

/// The golden file with one member of `ceilings` replaced.
fn with_ceiling(name: &str, member: &str, value: &Value) -> String {
    let mut document: Value = serde_json::from_str(&fixture(name)).expect("a JSON document");
    document["ceilings"][member] = value.clone();
    serde_json::to_string_pretty(&document).expect("a document")
}

/// KR-REQ-26.13: a document at the next version that holds no ceiling this build lacks is the
/// document this build writes: the same settings, read at the version this build writes, and the
/// next edit writes it at that version.
#[test]
fn a_document_one_version_ahead_with_no_new_ceiling_is_read_as_the_version_this_build_writes() {
    let ahead = load(&fixture("version-7.json"));
    assert_eq!(ahead.status.state, DocumentState::Loaded);
    assert!(!ahead.fails_closed());
    let document = ahead.document.clone().expect("the document is used");
    assert_eq!(document.version, configuration::VERSION);
    assert_eq!(document.ceilings.session_limit.as_ref(), Some(&16));
    assert_eq!(
        document.ceilings.grant_rights.as_ref(),
        Some(&vec!["session.view".to_owned()])
    );
    assert!(
        ahead
            .status
            .detail
            .as_str()
            .contains("version 7, read as version 6"),
        "{:?}",
        ahead.status
    );

    // The control: the same bytes at the version this build writes are the same document.
    let own = load(&fixture("version-7.json").replace("\"version\": 7", "\"version\": 6"));
    assert_eq!(own.status.state, DocumentState::Loaded);
    assert_eq!(own.document, ahead.document);

    let edited = configuration::edit(
        &ahead,
        &Change::SleepInhibition(SleepInhibitionSetting::Off),
    )
    .expect("a document this build reads is edited");
    let written: Value = serde_json::from_str(&edited.contents).expect("a JSON document");
    assert_eq!(
        written["version"], 6,
        "the edit writes the version this build writes"
    );
    assert_eq!(written["ceilings"]["session_limit"], 16);
    for member in ["description_budgets", "limits"] {
        assert!(
            written["ceilings"].get(member).is_none(),
            "a document that does not use the ceiling writes no member for it: {member}"
        );
    }
}

/// KR-REQ-26.13: a ceiling this build lacks, in any form, makes the document unusable whole, and
/// the file is left as it is: the host fails closed, the restrictions accepted before stay in
/// force, and nothing is read out of the document, since reading the rest would run the host
/// without the ceiling the owner wrote.
#[test]
fn a_ceiling_this_build_lacks_makes_the_document_unusable_in_every_form() {
    let empty = Value::Object(serde_json::Map::new());
    {
        // No release has this ceiling: the name stands for whatever a later release adds.
        let (name, member) = ("version-6.json", "a_ceiling_no_release_has_yet");
        let mut object = serde_json::Map::new();
        object.insert("bytes".to_owned(), Value::from(7));
        let set = with_ceiling(name, member, &Value::Object(object));
        let forms = [
            ("set", set.clone()),
            ("null", with_ceiling(name, member, &Value::Null)),
            ("empty", with_ceiling(name, member, &empty)),
        ];
        // At the version this build writes and at the one it reads through: a document at the
        // read-through version is read as the one this build writes, and a ceiling it lacks makes
        // it unusable all the same.
        for (form, text) in forms {
            for version in [6, 7] {
                let text = text.replace("\"version\": 6", &format!("\"version\": {version}"));
                let loaded = load(&text);
                assert_eq!(
                    loaded.status.state,
                    DocumentState::Invalid,
                    "{member} {form} at version {version}: {:?}",
                    loaded.status
                );
                assert!(
                    loaded.fails_closed(),
                    "{member} {form} at version {version}"
                );
                assert!(
                    loaded.document.is_none(),
                    "{member} {form} at version {version}: nothing is read out of a document with a ceiling this build lacks"
                );
            }
        }
        // The same ceiling at the version before is refused alike: the version does not make a
        // name known.
        let at_five = set.replace("\"version\": 6", "\"version\": 5");
        assert_eq!(
            load(&at_five).status.state,
            DocumentState::Invalid,
            "{member}"
        );
    }
}

/// KR-REQ-26.13: the version after the one this build reads through is still one it does not know.
#[test]
fn a_document_two_versions_ahead_is_still_a_version_this_build_does_not_know() {
    let loaded = load(&fixture("version-7.json").replace("\"version\": 7", "\"version\": 8"));
    assert_eq!(loaded.status.state, DocumentState::UnknownVersion);
    assert!(loaded.fails_closed());
    assert!(loaded.document.is_none());
}

/// KR-REQ-26.13: what the later release writes with no ceiling set is what this build writes
/// with the version it reads it at, so a host moving between the two keeps one document.
#[test]
fn the_document_this_build_writes_is_the_golden_document_at_the_version_it_writes() {
    let loaded = load(&fixture("version-7.json"));
    let document: ConfigurationDocument = loaded.document.expect("the document is used");
    assert_eq!(
        configuration::contents(&document),
        fixture("version-6.json"),
    );
    // And the golden that is already at the version this build writes is read as it is and
    // written as it was: the document with no limits.
    let own = load(&fixture("version-6.json"));
    assert_eq!(own.status.state, DocumentState::Loaded);
    assert!(
        !own.status.detail.as_str().contains("read as"),
        "{:?}",
        own.status
    );
    assert_eq!(
        configuration::contents(&own.document.expect("the document is used")),
        fixture("version-6.json"),
    );
}

/// KR-REQ-26.13: the documents the release before wrote, and the one before that, are read as
/// version 6, with the settings they hold, and reading changes nothing: the limits fixtures, which
/// hold a ceiling that the older release did not read, are documents here, and the file is
/// rewritten only by the next edit.
#[test]
fn every_earlier_document_is_read_as_the_version_this_build_writes() {
    for (name, written_at) in [
        ("version-5.json", 5),
        ("version-5-description-budgets.json", 5),
        ("version-5-limits.json", 5),
        ("version-4.json", 4),
        ("version-4-description-budgets.json", 4),
        ("version-4-limits.json", 4),
    ] {
        let text = fixture(name);
        let loaded = load(&text);
        assert_eq!(
            loaded.status.state,
            DocumentState::Loaded,
            "{name}: {:?}",
            loaded.status
        );
        assert!(!loaded.fails_closed(), "{name}");
        assert!(
            loaded
                .status
                .detail
                .as_str()
                .contains(&format!("version {written_at}, read as version 6")),
            "{name}: {:?}",
            loaded.status
        );
        let document = loaded.document.expect("the document is used");
        assert_eq!(document.version, configuration::VERSION, "{name}");
        // What the writer writes of it is the same document at the version this build writes.
        assert_eq!(
            configuration::contents(&document),
            text.replace(&format!("\"version\": {written_at}"), "\"version\": 6"),
            "{name}"
        );
    }
}

/// The five limits the golden documents set.
fn the_golden_limits() -> ConfiguredLimits {
    ConfiguredLimits {
        control_frame_bytes: Nullable::some(917_504),
        input_frame_bytes: Nullable::some(16_384),
        outstanding_mutations: Nullable::some(4),
        attachments_per_host: Nullable::some(16),
        send_queue_bytes: Nullable::some(4_194_304),
    }
}

/// KR-REQ-26.13, KR-REQ-09.22: the owner's limits are a ceiling this build has, at the version it
/// writes: the golden document is read with the five limits set, this build writes it back byte
/// for byte, and the edit that sets them writes the same bytes from the document with none. The
/// version-5 document that holds them is read as version 6 with the same values, and
/// the reader changes nothing in it.
#[test]
fn this_build_writes_the_golden_document_with_the_limits_byte_for_byte() {
    let golden = fixture("version-6-limits.json");
    let loaded = load(&golden);
    assert_eq!(
        loaded.status.state,
        DocumentState::Loaded,
        "{:?}",
        loaded.status
    );
    assert!(!loaded.fails_closed());
    let document: ConfigurationDocument = loaded.document.expect("the document is used");
    assert_eq!(document.version, configuration::VERSION);
    assert_eq!(document.ceilings.limits, Some(the_golden_limits()));
    assert_eq!(configuration::contents(&document), golden);

    let none = load(&fixture("version-6.json"));
    let edited = configuration::edit(&none, &Change::Limits(Some(the_golden_limits())))
        .expect("a document this build reads is edited");
    let mut written = edited.document.clone();
    assert_eq!(written.revision, 4, "the edit raised the revision");
    written.revision = 3;
    assert_eq!(configuration::contents(&written), golden);

    // The version-5 document that holds the limits: the reading is version-blind for a ceiling
    // this build knows, and the text it was read from is the owner's, as it was.
    let old = fixture("version-5-limits.json");
    let read = load(&old);
    assert_eq!(
        read.status.state,
        DocumentState::Loaded,
        "{:?}",
        read.status
    );
    assert!(
        read.status
            .detail
            .as_str()
            .contains("version 5, read as version 6"),
        "{:?}",
        read.status
    );
    let read = read.document.expect("the document is used");
    assert_eq!(read.version, configuration::VERSION);
    assert_eq!(read.ceilings.limits, Some(the_golden_limits()));
    assert_eq!(
        configuration::contents(&read),
        old.replace("\"version\": 5", "\"version\": 6")
    );
}

/// KR-REQ-09.22: a change with no limit chosen is no member at all, and a change that names some
/// writes exactly those: the others are written as `null`, which reads as left out.
#[test]
fn a_change_of_the_limits_with_none_chosen_leaves_no_member_and_one_chosen_writes_that_one() {
    let loaded = load(&fixture("version-6-limits.json"));
    for change in [
        Change::Limits(None),
        Change::Limits(Some(ConfiguredLimits::default())),
    ] {
        let cleared = configuration::edit(&loaded, &change).expect("the edit is applied");
        assert_eq!(cleared.document.ceilings.limits, None);
        assert!(
            !cleared.contents.contains("\"limits\""),
            "{}",
            cleared.contents
        );
    }
    let one = ConfiguredLimits {
        send_queue_bytes: Nullable::some(4_194_304),
        ..ConfiguredLimits::default()
    };
    let edited = configuration::edit(&loaded, &Change::Limits(Some(one))).expect("an edit");
    assert_eq!(edited.document.ceilings.limits, Some(one));
    let written: Value = serde_json::from_str(&edited.contents).expect("a JSON document");
    assert_eq!(written["ceilings"]["limits"]["send_queue_bytes"], 4_194_304);
    assert_eq!(
        written["ceilings"]["limits"]["control_frame_bytes"],
        Value::Null
    );
    assert_eq!(
        configuration::load(Some(edited.contents.as_bytes())).document,
        Some(edited.document),
        "what the edit writes reads back as the document it made"
    );
}

/// KR-REQ-22.10: the owner's description budgets are a ceiling this build has, at the version it
/// writes: the golden document is read with both budgets set, and this build writes it back byte
/// for byte.
#[test]
fn this_build_writes_the_golden_document_with_the_description_budgets_byte_for_byte() {
    let golden = fixture("version-6-description-budgets.json");
    let loaded = load(&golden);
    assert_eq!(
        loaded.status.state,
        DocumentState::Loaded,
        "{:?}",
        loaded.status
    );
    assert!(!loaded.fails_closed());
    let document: ConfigurationDocument = loaded.document.expect("the document is used");
    assert_eq!(document.version, configuration::VERSION);
    let budgets = document
        .ceilings
        .description_budgets
        .expect("the document sets the budgets");
    assert_eq!(budgets.process_memory_bytes.as_ref(), Some(&(2 << 30)));
    assert_eq!(budgets.reserve_bytes.as_ref(), Some(&(2 << 30)));
    assert_eq!(configuration::contents(&document), golden);
}

/// KR-REQ-22.10: a document without the member reads as before, `null` reads as absent, one budget
/// alone is a document, and a member the budgets do not have, at any depth, makes the document
/// unusable whole.
#[test]
fn the_description_budgets_read_as_absent_as_one_budget_or_as_a_document_that_is_refused() {
    let name = "version-4-description-budgets.json";
    let member = "description_budgets";

    let absent = load(&fixture("version-4.json"));
    let document = absent.document.expect("the document is used");
    assert_eq!(document.ceilings.description_budgets, None);

    let null = load(&with_ceiling(name, member, &Value::Null));
    assert_eq!(
        null.status.state,
        DocumentState::Loaded,
        "{:?}",
        null.status
    );
    assert_eq!(
        null.document
            .expect("the document is used")
            .ceilings
            .description_budgets,
        None,
        "null is absent"
    );

    let one = load(&with_ceiling(
        name,
        member,
        &serde_json::json!({ "reserve_bytes": 3_221_225_472u64 }),
    ));
    assert_eq!(one.status.state, DocumentState::Loaded, "{:?}", one.status);
    let budgets = one
        .document
        .expect("the document is used")
        .ceilings
        .description_budgets
        .expect("the budgets are set");
    assert_eq!(budgets.process_memory_bytes.as_ref(), None);
    assert_eq!(budgets.reserve_bytes.as_ref(), Some(&3_221_225_472));

    for (what, value) in [
        (
            "a nested unknown member",
            serde_json::json!({ "process_memory_bytes": 1, "reserve_bytes": 2, "soft_bytes": 3 }),
        ),
        (
            "a budget that is not a number",
            serde_json::json!({ "reserve_bytes": "big" }),
        ),
        (
            "a budget below zero",
            serde_json::json!({ "process_memory_bytes": -1 }),
        ),
    ] {
        let loaded = load(&with_ceiling(name, member, &value));
        assert_eq!(
            loaded.status.state,
            DocumentState::Invalid,
            "{what}: {:?}",
            loaded.status
        );
        assert!(loaded.fails_closed(), "{what}");
        assert!(
            loaded.document.is_none(),
            "{what}: nothing is read out of it"
        );
    }
}

/// KR-REQ-22.10: a document that holds a description budget the host cannot honour is unusable
/// whole, as one with a session ceiling of 0 is, and says which rule it broke: the host fails
/// closed and nothing is read out of it.
#[test]
fn a_document_with_a_description_budget_the_host_cannot_honour_is_unusable() {
    let name = "version-4-description-budgets.json";
    let member = "description_budgets";
    for (what, value, rule) in [
        (
            "a ceiling of 0",
            serde_json::json!({ "process_memory_bytes": 0 }),
            "the description process's memory ceiling is more than 0 and at most 4 GiB",
        ),
        (
            "a ceiling above 4 GiB",
            serde_json::json!({ "process_memory_bytes": 4_294_967_297u64 }),
            "the description process's memory ceiling is more than 0 and at most 4 GiB",
        ),
        (
            "a reserve below 1 GiB",
            serde_json::json!({ "reserve_bytes": 1_073_741_823u64 }),
            "the description reserve is at least 1 GiB",
        ),
    ] {
        let loaded = load(&with_ceiling(name, member, &value));
        assert_eq!(
            loaded.status.state,
            DocumentState::Invalid,
            "{what}: {:?}",
            loaded.status
        );
        assert!(loaded.fails_closed(), "{what}");
        assert!(
            loaded.document.is_none(),
            "{what}: nothing is read out of it"
        );
        assert!(
            loaded.status.detail.as_str().contains(rule),
            "{what}: {:?}",
            loaded.status
        );
    }
    // The edges are the owner's: 4 GiB exactly, and a reserve of exactly 1 GiB.
    for value in [
        serde_json::json!({ "process_memory_bytes": 4_294_967_296u64 }),
        serde_json::json!({ "reserve_bytes": 1_073_741_824u64 }),
    ] {
        let loaded = load(&with_ceiling(name, member, &value));
        assert_eq!(
            loaded.status.state,
            DocumentState::Loaded,
            "{value}: {:?}",
            loaded.status
        );
    }
}

/// KR-REQ-26.10, KR-REQ-09.22: a document names the owner's limits when `ceilings` has a `limits`
/// member in any form, a value, `null` or an empty object, because a release before them refuses
/// all three; a document that does not name the member, and one whose `ceilings` is not a
/// section, do not. Text that is not JSON is an error and never an answer of "no limits".
#[test]
fn a_document_names_the_limits_in_every_form_a_release_before_them_refuses() {
    for (text, named) in [
        (fixture("version-6-limits.json"), true),
        (fixture("version-5-limits.json"), true),
        (
            r#"{"version": 4, "ceilings": {"limits": {}}}"#.to_owned(),
            true,
        ),
        (
            r#"{"version": 4, "ceilings": {"limits": null}}"#.to_owned(),
            true,
        ),
        (
            r#"{"ceilings": {"session_limit": 3, "limits": {"send_queue_bytes": 1}}}"#.to_owned(),
            true,
        ),
        (fixture("version-6.json"), false),
        (fixture("version-6-description-budgets.json"), false),
        (fixture("version-5.json"), false),
        (fixture("version-5-description-budgets.json"), false),
        (r#"{"version": 5}"#.to_owned(), false),
        (r#"{"ceilings": {}}"#.to_owned(), false),
        (r#"{"ceilings": null}"#.to_owned(), false),
        (r#"{"ceilings": [{"limits": {}}]}"#.to_owned(), false),
        (r#"{"limits": {}}"#.to_owned(), false),
        (r#"[]"#.to_owned(), false),
    ] {
        assert_eq!(
            configuration::holds_limits(text.as_bytes()).expect("a JSON document"),
            named,
            "{text}"
        );
    }
    for text in ["", "{", "not json", "{\"ceilings\": {\"limits\": }}"] {
        assert!(
            configuration::holds_limits(text.as_bytes()).is_err(),
            "{text:?} is not a document that can be asked"
        );
    }
}

/// KR-REQ-10.02: a document names the platform proxy switch when `network` has a `platform_proxy`
/// member in any form, a value, `null` or an empty object, because a release before it refuses all
/// of them; a document that does not name the member, and one whose `network` is not a section, do
/// not. Text that is not JSON is an error and never an answer of "no switch".
#[test]
fn a_document_names_the_platform_proxy_switch_in_every_form_a_release_before_it_refuses() {
    for (text, named) in [
        (
            r#"{"version": 6, "network": {"platform_proxy": true}}"#.to_owned(),
            true,
        ),
        (
            r#"{"version": 6, "network": {"platform_proxy": false}}"#.to_owned(),
            true,
        ),
        (
            r#"{"version": 6, "network": {"platform_proxy": null}}"#.to_owned(),
            true,
        ),
        (
            r#"{"version": 5, "network": {"platform_proxy": {}}}"#.to_owned(),
            true,
        ),
        (r#"{"network": {"platform_proxy": true}}"#.to_owned(), true),
        (fixture("version-6.json"), false),
        (fixture("version-5.json"), false),
        (fixture("version-6-limits.json"), false),
        (r#"{"version": 6}"#.to_owned(), false),
        (r#"{"network": {}}"#.to_owned(), false),
        (r#"{"network": null}"#.to_owned(), false),
        (
            r#"{"network": [{"platform_proxy": true}]}"#.to_owned(),
            false,
        ),
        (r#"{"platform_proxy": true}"#.to_owned(), false),
        (r#"{"voice": {"platform_proxy": true}}"#.to_owned(), false),
        (r#"[]"#.to_owned(), false),
    ] {
        assert_eq!(
            configuration::holds_platform_proxy(text.as_bytes()).expect("a JSON document"),
            named,
            "{text}"
        );
    }
    for text in ["", "{", "not json", "{\"network\": {\"platform_proxy\": }}"] {
        assert!(
            configuration::holds_platform_proxy(text.as_bytes()).is_err(),
            "{text:?} is not a document that can be asked"
        );
    }
}

/// KR-REQ-10.02: the platform proxy switch is written only when the owner set it. A document that
/// never set it and one the owner wrote with `null` are written with no member, so the release
/// before reads the document of a host that never chose; `false` and `true` are written, and that
/// release refuses them as a member it does not know. Both writers are read: the one that records
/// the accepted copy and the one an owner's edit goes through.
#[test]
fn the_platform_proxy_switch_is_written_only_when_the_owner_set_it() {
    let own = fixture("version-6.json");
    let mut states: Vec<(&str, String, Option<bool>)> = vec![("unset", own.clone(), None)];
    for (state, member, written) in [
        ("null", Value::Null, None),
        ("false", Value::Bool(false), Some(false)),
        ("true", Value::Bool(true), Some(true)),
    ] {
        let mut document: Value = serde_json::from_str(&own).expect("a JSON document");
        document["network"]["platform_proxy"] = member;
        let text = serde_json::to_string_pretty(&document).expect("a document");
        states.push((state, text, written));
    }
    for (state, text, written) in states {
        let loaded = load(&text);
        assert_eq!(
            loaded.status.state,
            DocumentState::Loaded,
            "{state}: {:?}",
            loaded.status
        );
        let document: ConfigurationDocument =
            loaded.document.clone().expect("the document is used");
        assert_eq!(
            document.network.platform_proxy(),
            written == Some(true),
            "{state}"
        );
        let edited = configuration::edit(
            &loaded,
            &Change::SleepInhibition(SleepInhibitionSetting::Off),
        )
        .expect("a document this build reads is edited");
        for (writer, contents) in [
            ("the accepted copy", configuration::contents(&document)),
            ("an edit", edited.contents),
        ] {
            let written_document: Value = serde_json::from_str(&contents).expect("a JSON document");
            assert_eq!(
                written_document["network"].get("platform_proxy"),
                written.map(Value::Bool).as_ref(),
                "{state}, by {writer}"
            );
        }
    }
}

/// KR-REQ-26.13, KR-REQ-10.02: the versions of the raise as literals, so that a constant left at an
/// older value moves a case that does not follow the constant: this build writes 6 and reads through
/// 7. A document at 7 is read strictly, and one at 8 is a version it does not know.
#[test]
fn the_document_is_written_at_6_and_read_through_7() {
    assert_eq!(
        (configuration::VERSION, configuration::READS_THROUGH),
        (6, 7)
    );
    let own = fixture("version-6.json");
    for (version, state) in [
        (5, DocumentState::Loaded),
        (6, DocumentState::Loaded),
        (7, DocumentState::Loaded),
        (8, DocumentState::UnknownVersion),
    ] {
        let text = own.replace("\"version\": 6", &format!("\"version\": {version}"));
        assert_eq!(load(&text).status.state, state, "version {version}");
    }
    let mut document: Value =
        serde_json::from_str(&fixture("version-7.json")).expect("a JSON document");
    document["network"]["a_member_a_later_release_adds"] = Value::Bool(true);
    let loaded = load(&serde_json::to_string_pretty(&document).expect("a document"));
    assert_eq!(
        loaded.status.state,
        DocumentState::Invalid,
        "{:?}",
        loaded.status
    );
    assert!(loaded.fails_closed());
}
