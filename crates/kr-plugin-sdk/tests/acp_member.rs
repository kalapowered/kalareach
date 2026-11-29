//! The `acp` member of a connector table, as the package validator reads it.
//!
//! The host's ACP client reads these facts about one agent from the verified table: the protocol
//! version, the dialect, the tool kinds a person may allow once and the prompt prefixes that are
//! refused. The validator every host, publisher and pipeline runs decides what a table may say.
//! These cases build a whole package directory around the example connector and run that validator
//! on it.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-11.26 | a table's `acp` member is read from the verified connector table; one that names another protocol version, repeats a kind, leaves out a refused prefix or lists a prefix that is not one punctuation character is refused, each for its own reason |

use std::path::Path;

use kr_plugin_sdk::example;
use kr_plugin_sdk::package::{CONNECTOR_FILE, MANIFEST_FILE, PRESENTATION_FILE};
use kr_plugin_sdk::validate::{Finding, FindingCode, Validated, validate_package_directory};
use serde_json::{Value, json};

/// An `acp` member that passes the contract.
fn member() -> Value {
    json!({
        "protocol_version": 1,
        "dialect": "qoder",
        "allowed_kinds": ["read", "search", "edit", "delete", "move", "execute", "fetch"],
        "text_prefixes": ["/", "$"]
    })
}

/// The example connector package with `member` as its table's `acp` member, under the range that
/// a package that states the member declares.
fn validate_with(member: &Value, range: &str) -> Validated {
    let presentation = example::example_connector_presentation_json();
    let mut table: Value =
        serde_json::from_str(&example::example_connector_table_json()).expect("the example table");
    table["acp"] = member.clone();
    let table_bytes = serde_json::to_string_pretty(&table).expect("the table serialises");
    let mut manifest: Value = serde_json::to_value(example::example_connector_manifest(
        presentation.as_bytes(),
        table_bytes.as_bytes(),
    ))
    .expect("the manifest serialises");
    manifest["sdk_range"] = json!(range);
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let package = temporary.path().join("package");
    std::fs::create_dir_all(&package).expect("the package directory");
    std::fs::write(package.join(PRESENTATION_FILE), presentation.as_bytes())
        .expect("the presentation writes");
    std::fs::write(package.join(CONNECTOR_FILE), table_bytes.as_bytes()).expect("the table writes");
    std::fs::write(
        package.join(MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest)
            .expect("the manifest serialises")
            .as_bytes(),
    )
    .expect("the manifest writes");
    validate_package_directory(Path::new(&package))
}

/// The findings for `member` under the range a package that states it declares.
fn findings_of(member: &Value) -> Vec<Finding> {
    validate_with(member, ">=0.1.11, <0.2.0").report.findings
}

/// Whether `findings` holds one of the table's with a detail that begins with `reason`.
fn has(findings: &[Finding], reason: &str) -> bool {
    findings.iter().any(|finding| {
        finding.code == FindingCode::ConnectorTableInvalid && finding.detail.starts_with(reason)
    })
}

/// KR-REQ-11.26: a member is read from the verified table whole.
#[test]
fn kr_req_11_26_an_acp_member_is_read_from_the_table() {
    let validated = validate_with(&member(), ">=0.1.11, <0.2.0");
    assert!(
        validated.report.is_valid(),
        "{:?}",
        validated.report.findings
    );
    let package = validated.package.expect("the package");
    let read = package
        .connector
        .as_ref()
        .and_then(|table| table.acp.as_ref())
        .expect("the table states the member");
    assert!(read.allows_kind("execute") && !read.allows_kind("think"));
    assert_eq!(
        serde_json::to_value(read).expect("the member serialises"),
        member()
    );
}

/// KR-REQ-11.26: the client speaks one protocol version, and a table that pins another is refused.
#[test]
fn kr_req_11_26_a_member_that_names_another_protocol_version_is_refused() {
    let mut member = member();
    member["protocol_version"] = json!(2);
    let findings = findings_of(&member);
    assert!(
        has(&findings, "the acp member names protocol version 2"),
        "{findings:?}"
    );
}

/// KR-REQ-11.26: a kind listed twice is a table that says one thing in two places.
#[test]
fn kr_req_11_26_a_member_that_repeats_a_kind_is_refused() {
    let mut member = member();
    member["allowed_kinds"] = json!(["read", "edit", "read"]);
    let findings = findings_of(&member);
    assert!(
        has(&findings, "the acp member lists the kind read twice"),
        "{findings:?}"
    );
}

/// KR-REQ-11.26: a table cannot take `/` or `$` off the refused prefixes, each for its own reason.
#[test]
fn kr_req_11_26_a_member_that_leaves_out_a_refused_prefix_is_refused() {
    for (listed, left_out) in [(json!(["$"]), "/"), (json!(["/"]), "$")] {
        let mut member = member();
        member["text_prefixes"] = listed;
        let findings = findings_of(&member);
        assert!(
            has(
                &findings,
                &format!("the acp member does not list the refused prefix {left_out}")
            ),
            "{findings:?}"
        );
    }
}

/// KR-REQ-11.26: a prefix is one ASCII punctuation character, listed once, and the list is bounded.
#[test]
fn kr_req_11_26_a_member_with_a_malformed_prefix_is_refused() {
    for (listed, reason) in [
        (
            json!(["/", "$", "!!"]),
            "the acp member lists the prefix !! ",
        ),
        (json!(["/", "$", "a"]), "the acp member lists the prefix a "),
        (
            json!(["/", "$", "/"]),
            "the acp member lists the prefix / twice",
        ),
        (
            json!(["/", "$", "!", "#", "%", "&", "*", "+", "-"]),
            "the acp member lists 9 prefixes",
        ),
    ] {
        let mut member = member();
        member["text_prefixes"] = listed.clone();
        let findings = findings_of(&member);
        assert!(has(&findings, reason), "{listed}: {findings:?}");
    }
}

/// KR-REQ-11.26: a package that states the member under a range that admits an SDK before the
/// member is refused for its range, and one under a range with a prerelease part is too.
#[test]
fn kr_req_11_26_a_package_with_the_member_states_a_range_that_starts_at_its_version() {
    for range in [">=0.1.10, <0.2.0", ">=0.1.11-alpha, <0.2.0"] {
        let findings = validate_with(&member(), range).report.findings;
        assert!(
            has(&findings, "the table carries ConnectorManifest.acp"),
            "{range}: {findings:?}"
        );
    }
}
