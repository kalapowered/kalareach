//! Core's own plan runs the two cases of `tests/map_digest.rs` that write the key map and the command
//! lines to files, which an ordinary run leaves out: one step of the plan names both and the two
//! files they write, and one `[[ignored_run]]` entry gives that step's command as the loader expands
//! it. Each case also begins its doc block with the row it is evidence for. The cases read core's
//! real plan and the source of the program with the standard library, so they start no program and
//! need no installed package.

use std::path::{Path, PathBuf};

use kr_conformance::plan::Platform;
use kr_conformance::plan_file::{self, Plan, ReadingKind, Runs, StepDef, Values};

const KEY_MAP: &str = "the_key_map_is_written_whole_to_the_file_named_by_the_variable";
const COMMAND_LINES: &str =
    "the_command_lines_of_every_selection_are_written_whole_to_the_file_named_by_the_variable";
const KEY_MAP_ROW: &str = "KR-REQ-29.01, the part about mapping tests to acceptance identifiers:";
const COMMAND_LINES_ROW: &str = "KR-REQ-29.01, the part about reproducible commands:";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn core_plan() -> Plan {
    Plan::load(&repository(), None).expect("core's plan file")
}

/// The steps of the plan whose command names one of the two cases.
fn steps_of_the_cases(plan: &Plan) -> Vec<&StepDef> {
    plan.steps
        .iter()
        .filter(|step| {
            step.command
                .iter()
                .any(|word| word == KEY_MAP || word == COMMAND_LINES)
        })
        .collect()
}

/// The one step that runs the cases.
fn the_step(plan: &Plan) -> &StepDef {
    let found = steps_of_the_cases(plan);
    assert_eq!(
        found.len(),
        1,
        "the steps that run the two cases: {found:?}"
    );
    found[0]
}

/// The `///` lines directly above the attributes of the case `name` in `tests/map_digest.rs`.
fn doc_block(name: &str) -> Vec<String> {
    let path = repository().join("tests/conformance/tests/map_digest.rs");
    let text = std::fs::read_to_string(path).expect("the source of the program");
    let lines: Vec<&str> = text.lines().collect();
    let declaration = format!("fn {name}(");
    let at = lines
        .iter()
        .position(|line| line.trim_start().starts_with(&declaration))
        .unwrap_or_else(|| panic!("the program has no case `{name}`"));
    let mut attributes = at;
    while attributes > 0 && lines[attributes - 1].trim_start().starts_with("#[") {
        attributes -= 1;
    }
    let mut first = attributes;
    while first > 0 && lines[first - 1].trim_start().starts_with("///") {
        first -= 1;
    }
    lines[first..attributes]
        .iter()
        .map(|line| line.trim_start().to_owned())
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// plan runs the two cases that write the key map and the command lines in one step, on Linux only,
/// in the TypeScript group, with the arguments that select exactly those two ignored cases, and
/// states the time it took on Linux, the one platform it runs on, with the run it was measured at,
/// as the plan's cut into parts by time needs of every step.
#[test]
fn the_plan_runs_the_two_map_digest_cases_in_one_linux_step_of_the_typescript_group() {
    let plan = core_plan();
    let step = the_step(&plan);
    assert_eq!(
        step.command,
        [
            "cargo",
            "test",
            "--locked",
            "-p",
            "kr-conformance",
            "--test",
            "map_digest",
            "--",
            "--ignored",
            "--exact",
            KEY_MAP,
            COMMAND_LINES,
        ]
    );
    assert_eq!(step.group, "typescript");
    assert_eq!(step.platforms, [Platform::Linux]);
    assert_eq!(step.reading, ReadingKind::Cargo);
    assert_eq!(
        step.weight.keys().map(String::as_str).collect::<Vec<_>>(),
        [Platform::Linux.name()],
        "{step:?}"
    );
    assert!(
        step.weighed
            .as_deref()
            .is_some_and(|run| !run.trim().is_empty()),
        "{step:?}"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// step that runs the two cases gives each of them a file of its own, one name directly below the
/// run's scratch folder, which lies outside the repository: the two files are not one, neither is
/// `.` or `..`, and neither lies in a folder that nothing has made.
#[test]
fn the_step_gives_each_map_digest_case_a_file_below_the_scratch_folder() {
    let plan = core_plan();
    let step = the_step(&plan);
    let mut files = Vec::new();
    for variable in ["KR_KEY_MAP_OUT", "KR_COMMAND_LINES_OUT"] {
        let value = step.env.get(variable);
        let name = value.and_then(|value| value.strip_prefix("{scratch}/"));
        assert!(
            name.is_some_and(|name| !matches!(name, "" | "." | "..") && !name.contains('/')),
            "{variable}: {value:?}"
        );
        files.push(value);
    }
    assert_ne!(files[0], files[1], "one file for both: {:?}", step.env);
    assert_eq!(step.env.len(), 2, "{:?}", step.env);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// plan's one entry for the program is of kind `plan`, covers both cases, and gives the step's
/// command as the loader expands it, word for word.
#[test]
fn the_plans_entry_for_the_map_digest_program_gives_the_steps_expanded_command() {
    let plan = core_plan();
    let step = the_step(&plan);
    let expanded = plan_file::expand(step, &Values::evidence("/tmp/e"), &[]).join(" ");
    assert!(expanded.ends_with(" --show-output"), "{expanded}");
    let entries: Vec<_> = plan
        .ignored_runs
        .iter()
        .filter(|entry| entry.package == "kr-conformance" && entry.target == "--test map_digest")
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].cases, [KEY_MAP, COMMAND_LINES]);
    let Runs::Plan { line } = &entries[0].runs else {
        panic!("the entry is not of kind `plan`: {:?}", entries[0].runs);
    };
    assert_eq!(*line, expanded);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the doc
/// block of each of the two cases begins with the row that the case is evidence for, so that the key
/// map keys it and the plan's entry covers a keyed ignored case.
#[test]
fn the_doc_block_of_each_map_digest_case_begins_with_its_row_line() {
    for (name, row) in [(KEY_MAP, KEY_MAP_ROW), (COMMAND_LINES, COMMAND_LINES_ROW)] {
        let block = doc_block(name);
        let first = block.first().map_or("", String::as_str);
        assert!(
            first.starts_with(&format!("/// {row}")),
            "{name}: the first line of its doc block is {first:?}"
        );
    }
}
