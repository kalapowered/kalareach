//! The `terminal_commands` member of a connector table, as the package validator reads it.
//!
//! A package lists the commands that its agent takes at its own terminal, each as a name and a
//! summary. The list describes commands and registers no operation. The validator every host,
//! publisher and pipeline runs decides what a table may say. These cases build a whole package
//! directory around the example connector and run that validator on it, and each case breaks the
//! member one way.

use std::path::Path;

use kr_plugin_sdk::example;
use kr_plugin_sdk::package::{CONNECTOR_FILE, MANIFEST_FILE, PRESENTATION_FILE};
use kr_plugin_sdk::terminal_commands::{MAX_NAME_CHARS, MAX_TERMINAL_COMMANDS};
use kr_plugin_sdk::text::Summary;
use kr_plugin_sdk::validate::{Finding, FindingCode, Validated, validate_package_directory};
use serde_json::{Value, json};

/// The range a package that states the member declares.
const STATES_THE_MEMBER: &str = ">=0.1.14, <0.2.0";

/// A member that passes the contract.
fn member() -> Value {
    json!([
        { "name": "help", "summary": "Shows the shortcuts the agent takes." },
        { "name": "compact", "summary": "Shortens the conversation so far." },
    ])
}

/// The example connector package with `member` as its table's `terminal_commands` member, or with
/// no such member where `member` is `None`, under `range`.
fn validate_with(member: Option<&Value>, range: &str) -> Validated {
    let presentation = example::example_connector_presentation_json();
    let mut table: Value =
        serde_json::from_str(&example::example_connector_table_json()).expect("the example table");
    if let Some(member) = member {
        table["terminal_commands"] = member.clone();
    }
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
    validate_with(Some(member), STATES_THE_MEMBER)
        .report
        .findings
}

/// Whether a package that states `member` under that range passes the check with no finding.
fn passes(member: &Value) -> bool {
    validate_with(Some(member), STATES_THE_MEMBER)
        .report
        .is_valid()
}

/// Whether `findings` holds one of the table's with a detail that begins with `reason`.
fn has(findings: &[Finding], reason: &str) -> bool {
    findings.iter().any(|finding| {
        finding.code == FindingCode::ConnectorTableInvalid && finding.detail.starts_with(reason)
    })
}

/// A list of one command named `name`, with a summary that passes.
fn named(name: &str) -> Value {
    json!([{ "name": name, "summary": "Does one thing." }])
}

/// A table that does not state the member declares no commands and is written as it was before.
#[test]
fn a_table_without_the_member_declares_no_commands_and_reads_as_before() {
    let validated = validate_with(None, ">=0.1.1, <0.2.0");
    assert!(
        validated.report.is_valid(),
        "{:?}",
        validated.report.findings
    );
    let table = validated
        .package
        .and_then(|package| package.connector)
        .expect("the package has a table");
    assert!(table.terminal_commands.is_none());
    let written = serde_json::to_value(&table).expect("the table serialises");
    assert!(
        written.get("terminal_commands").is_none(),
        "a table that declares none is written without the member"
    );
}

/// A member that passes is read from the verified table whole and written back as it was written.
#[test]
fn a_member_is_read_from_the_table_whole() {
    let validated = validate_with(Some(&member()), STATES_THE_MEMBER);
    assert!(
        validated.report.is_valid(),
        "{:?}",
        validated.report.findings
    );
    let table = validated
        .package
        .and_then(|package| package.connector)
        .expect("the package has a table");
    let read = table
        .terminal_commands
        .as_ref()
        .expect("the table states the member");
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].name, "help");
    assert_eq!(
        serde_json::to_value(read).expect("the member serialises"),
        member()
    );
}

/// A name with white space in it is not one token: a space, a no-break space and an ideographic
/// space are each refused.
#[test]
fn a_name_with_white_space_is_refused() {
    for name in ["two words", "no\u{00A0}break", "wide\u{3000}space"] {
        let findings = findings_of(&named(name));
        assert!(
            has(
                &findings,
                &format!(
                    "the terminal_commands member names the command {name:?}, which holds the white space"
                )
            ),
            "{name:?}: {findings:?}"
        );
    }
}

/// A name with a control character in it is refused: a carriage return would be an Enter, and a
/// line feed or an escape would be worse.
#[test]
fn a_name_with_a_control_character_is_refused() {
    for name in ["enter\r", "two\nlines", "esc\u{1b}[A", "nul\u{0}"] {
        let findings = findings_of(&named(name));
        assert!(
            has(
                &findings,
                &format!(
                    "the terminal_commands member names the command {name:?}, which holds the control character"
                )
            ),
            "{name:?}: {findings:?}"
        );
    }
}

/// A name is written without its marker: a leading `/` or `$`, and one inside the name, are refused.
#[test]
fn a_name_with_the_marker_is_refused() {
    for (name, marker) in [("/help", "/"), ("$skill", "$"), ("a/b", "/"), ("a$b", "$")] {
        let findings = findings_of(&named(name));
        assert!(
            has(
                &findings,
                &format!(
                    "the terminal_commands member names the command {name:?}, which holds the marker {marker}"
                )
            ),
            "{name:?}: {findings:?}"
        );
    }
}

/// A name is not empty and not past its own limit.
#[test]
fn a_name_that_is_empty_or_too_long_is_refused() {
    let findings = findings_of(&named(""));
    assert!(
        has(
            &findings,
            "the terminal_commands member names the command \"\", which is empty"
        ),
        "{findings:?}"
    );
    let longest = "n".repeat(MAX_NAME_CHARS);
    assert!(passes(&named(&longest)), "a name at the limit passes");
    let too_long = "n".repeat(MAX_NAME_CHARS + 1);
    let findings = findings_of(&named(&too_long));
    assert!(
        has(
            &findings,
            &format!(
                "the terminal_commands member names the command {too_long:?}, which is over the limit of {MAX_NAME_CHARS} characters"
            )
        ),
        "{findings:?}"
    );
}

/// Two entries with one name are a table that says one thing twice.
#[test]
fn a_name_listed_twice_is_refused() {
    let listed = json!([
        { "name": "help", "summary": "Shows the shortcuts." },
        { "name": "compact", "summary": "Shortens the conversation." },
        { "name": "help", "summary": "Shows them again." },
    ]);
    let findings = findings_of(&listed);
    assert!(
        has(
            &findings,
            "the terminal_commands member lists the command \"help\" twice"
        ),
        "{findings:?}"
    );
}

/// A summary is the package format's summary text: one at its limit passes and one past it is
/// refused where the table is read.
#[test]
fn a_summary_past_the_limit_is_refused() {
    let at_the_limit = "s".repeat(Summary::LIMIT);
    assert!(
        passes(&json!([{ "name": "help", "summary": at_the_limit }])),
        "a summary at the limit passes"
    );
    let past_the_limit = "s".repeat(Summary::LIMIT + 1);
    let findings = findings_of(&json!([{ "name": "help", "summary": past_the_limit }]));
    assert!(
        findings.iter().any(|finding| {
            finding.code == FindingCode::ManifestUnreadable
                && finding.detail.contains(&format!(
                    "summary is {} characters, over the {} character limit",
                    Summary::LIMIT + 1,
                    Summary::LIMIT
                ))
        }),
        "{findings:?}"
    );
}

/// The list holds at most its limit, and a list that holds none is refused: a table that declares
/// no commands leaves the member out.
#[test]
fn a_list_past_the_count_or_with_no_entry_is_refused() {
    let listed = |count: usize| -> Value {
        Value::Array(
            (0..count)
                .map(|index| json!({ "name": format!("command{index}"), "summary": "Does one thing." }))
                .collect(),
        )
    };
    assert!(
        passes(&listed(MAX_TERMINAL_COMMANDS)),
        "a list at the limit passes"
    );
    let findings = findings_of(&listed(MAX_TERMINAL_COMMANDS + 1));
    assert!(
        has(
            &findings,
            &format!(
                "the terminal_commands member lists {} commands, over the limit of {MAX_TERMINAL_COMMANDS}",
                MAX_TERMINAL_COMMANDS + 1
            )
        ),
        "{findings:?}"
    );
    let findings = findings_of(&json!([]));
    assert!(
        has(&findings, "the terminal_commands member lists no command"),
        "{findings:?}"
    );
}

/// A package that states the member under a range that admits an SDK before the member is refused
/// for its range, and one under a range with a prerelease part is too.
#[test]
fn a_package_with_the_member_states_a_range_that_starts_at_its_version() {
    for range in [">=0.1.1, <0.2.0", ">=0.1.13, <0.2.0"] {
        let findings = validate_with(Some(&member()), range).report.findings;
        assert!(
            has(
                &findings,
                "the table carries ConnectorManifest.terminal_commands, which arrived at SDK 0.1.14"
            ),
            "{range}: {findings:?}"
        );
    }
    let findings = validate_with(Some(&member()), ">=0.1.14-alpha, <0.2.0")
        .report
        .findings;
    assert!(
        has(
            &findings,
            "the table carries ConnectorManifest.terminal_commands"
        ) && findings
            .iter()
            .any(|finding| finding.detail.contains("has a prerelease part")),
        "{findings:?}"
    );
    let validated = validate_with(Some(&member()), STATES_THE_MEMBER);
    assert!(
        validated.report.is_valid(),
        "{:?}",
        validated.report.findings
    );
}
