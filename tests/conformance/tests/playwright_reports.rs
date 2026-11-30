//! The Playwright reader, over the JSON reports that Playwright 1.63.0 wrote: what each report says of
//! a test, its project and the run, and what the reader hands the aggregation.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The reports the folder holds, as their files name them.
const REPORTS: [&str; 5] = [
    "outcomes-merged",
    "outcomes-split",
    "stopped",
    "broken",
    "empty",
];

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js-reports/playwright-1.63.0")
}

/// Every string of `value` that starts with `/`, which is an absolute path of the machine that
/// captured the report: the stored reports write the capture's root as `${ROOT}`.
fn absolute_paths(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) if text.starts_with('/') => found.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| absolute_paths(item, found)),
        Value::Object(members) => members
            .values()
            .for_each(|member| absolute_paths(member, found)),
        _ => {}
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: each
/// captured report names the tool, its version and the command that wrote it, the version is the
/// one the report itself records, and a report keeps no path of the machine that captured it.
#[test]
fn each_captured_report_names_its_tool_version_and_command_and_keeps_no_path() {
    let provenance = std::fs::read_to_string(folder().join("PROVENANCE")).expect("a provenance");
    let field = |name: &str| {
        provenance
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("no `{name}` in the provenance"))
    };
    assert_eq!(field("tool"), "playwright");
    assert_eq!(field("version"), "1.63.0");
    assert!(!field("node").is_empty() && !field("date").is_empty());
    for name in REPORTS {
        assert!(
            field(&format!("command {name}")).contains("--reporter=json"),
            "{name}"
        );
        let text =
            std::fs::read_to_string(folder().join(format!("{name}.json"))).expect("a report");
        let value: Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["config"]["version"], "1.63.0", "{name}");
        assert!(
            value["suites"].is_array() && value["errors"].is_array(),
            "{name}"
        );
        assert!(
            value["config"]["rootDir"]
                .as_str()
                .is_some_and(|root| root.starts_with("${ROOT}/")),
            "{name}"
        );
        let mut absolute = Vec::new();
        absolute_paths(&value, &mut absolute);
        assert!(
            absolute.is_empty(),
            "{name}: a path of the capture machine: {absolute:?}"
        );
    }
}
