//! What the map keys in a file of tests run by Node's own runner, and where it keys them: the calls
//! of `test`, `it`, `describe` and `suite` that a default or a named import of `node:test` gives, the
//! two forms the map cannot see (an aliased import and a test declared with `t.test`), and the line
//! that Node reports for each test.

use std::path::{Path, PathBuf};

use kr_conformance::id::Identifier;
use kr_conformance::map::{self, Declarations, Map, Place, TypeScriptRead};
use kr_conformance::node;
use kr_conformance::typescript;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The directory whose installed compiler reads the sources, which have no `node_modules` of their
/// own.
fn compiler_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("apps")
        .join("companion")
}

/// The map of the tree of the sources in `node-forms`.
fn map_of_forms() -> Map {
    let directories = vec![".".to_owned()];
    let compiler = compiler_directory();
    map::build(
        &fixtures().join("node-forms"),
        &Declarations {
            case_tables: &[],
            lanes: &[],
            manifests: &[],
            ignored_runs: None,
            plan_commands: &[],
            typescript: Some(TypeScriptRead {
                packages: directories.as_slice(),
                skip_directories: &[],
                compiler_from: &[],
                compiler: Some(&compiler),
            }),
            scripts: &[],
            lane_directories: &[],
        },
    )
}

/// The titles of the tests that `file` has keyed to the row, in the map's order.
fn keyed(map: &Map, file: &str) -> Vec<String> {
    let row = "KR-REQ-06.01".parse::<Identifier>().expect("an identifier");
    map.keys
        .get(&row)
        .into_iter()
        .flat_map(|places| places.keys())
        .filter_map(|place| match place {
            Place::TypeScript {
                file: named, title, ..
            } if named == file => Some(title.clone()),
            _ => None,
        })
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs, in a file of Node's tests: the
/// calls of `test` by the default import, of `it` and `describe` by the named imports, and of
/// `suite` key their tests, each under the titles of the suites around it.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs"]
fn the_default_import_and_the_named_imports_of_node_test_key_their_tests() {
    let map = map_of_forms();
    assert!(map.problems.is_empty(), "{:?}", map.problems);
    let mut titles = keyed(&map, "forms.mjs");
    titles.sort();
    assert_eq!(
        titles,
        [
            "a suite a test by the default import in a suite",
            "a suite a test by the named import",
            "a suite by its other name a test in it",
            "a test by the default import",
        ]
    );
}

/// KR-REQ-29.01: a call by an alias of the import (`import { test as spec }`) and a test declared
/// with `t.test` inside another test are not keyed, since the map reads the name of the call; the
/// test that holds the subtest is.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs"]
fn an_aliased_import_and_a_subtest_are_not_keyed() {
    let map = map_of_forms();
    assert!(map.problems.is_empty(), "{:?}", map.problems);
    assert_eq!(keyed(&map, "limits.mjs"), ["a test with a subtest"]);
}

/// KR-REQ-29.01: the line that the map keys a test at is the line that Node reports for it. The
/// sources that the stored report was captured from hold a call split across lines, a chained
/// `.skip`, the rows of a loop and tests in suites; the line of each test of the report is the line
/// that the facts script gives a call of a test, where its callee ends and its arguments open, but
/// for the two tests declared with `t.test`, whose calls the map does not read.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs"]
fn the_line_of_each_test_that_node_reports_is_the_line_the_map_keys() {
    let reports = fixtures().join("js-reports");
    let text = std::fs::read_to_string(reports.join("node-22.23.2/outcomes.jsonl"))
        .expect("the report")
        .replace("${ROOT}", "/r");
    let report = node::parse(&text, Path::new("/r")).expect("the report is readable");
    let facts = typescript::read(
        &reports,
        &[std::path::absolute(compiler_directory()).expect("a path")],
        &["node-sources/outcomes.mjs".to_owned()],
    )
    .expect("the sources are readable");
    let lines: Vec<usize> = facts.files[0]
        .calls
        .iter()
        .filter(|call| call.kind == "test")
        .map(|call| call.reported)
        .collect();
    assert!(report.cases.len() > 15, "{:?}", report.cases);
    for case in &report.cases {
        let subtest = case
            .titles
            .first()
            .is_some_and(|title| title == "with subtests")
            && case.titles.len() == 2;
        assert_eq!(
            lines.contains(&case.line),
            !subtest,
            "{:?} at line {}: the map's lines are {lines:?}",
            case.titles,
            case.line
        );
    }
}
