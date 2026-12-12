//! What the landing workflow keeps of the tests that need a browser, a desktop session or a phone.
//!
//! Section 21 names a tool for each class of test and asks for the tests' screenshots to be kept in
//! `KR_TEST_ARTIFACTS_DIR` and collected into the CI artifact store. A workflow is how that is
//! delivered, so these hold the things a deleted or disabled step or a moved file would lose without
//! any job going red: the check that refuses a run with no screenshot kept, run on real
//! directories; a job for each class of test on the runner the workflow gives it, whose step is not
//! disabled and runs under the condition the workflow gives it, with the matrix leg that condition
//! names still in the matrix; the landing workflow's triggers; the evidence check and the strict
//! uploads, neither disabled, each made by the upload action of the directory the tests write to,
//! after the step that writes last, none of them cut short or kept for less than the repository's
//! default; and the table of those jobs in the conformance document. It reads the workflow as text,
//! line by line, which holds its layout (jobs at two spaces, steps at six, a trigger or a key on a
//! line of its own, no comment after a compared value, though a comment after a job's name is read
//! as that job's header): a reformatting fails it loudly. What it does not read is what a step's
//! command does, except for the step that runs the release tree's ignored cases, whose keys and
//! command block the case for the shell-packages job holds whole, and the two steps of the browser
//! shards' check, whose command blocks their cases hold whole: any other step that swallows its
//! failure (`|| true`), runs no test (`--no-run`), leaves early or changes the shell it runs in is
//! not looked for.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Runs the evidence check on an evidence directory and a directory to search for strays.
fn check(evidence: &Path, strays: &Path) -> Option<i32> {
    Command::new("bash")
        .arg(repository().join("scripts/check-test-evidence.sh"))
        .arg(evidence)
        .arg("companion-screenshots")
        .arg(strays)
        .output()
        .expect("bash runs")
        .status
        .code()
}

/// KR-REQ-21.02 and KR-REQ-27.03: a run whose browser tests kept their screenshots in the evidence
/// directory passes, and a run that kept none, or left one in the temporary directory where the
/// runner would lose it, fails.
#[test]
fn a_run_that_kept_no_screenshot_in_the_evidence_directory_fails() {
    let evidence = TempDir::new().expect("a directory");
    let strays = TempDir::new().expect("a directory");

    // Nothing was kept: the evidence directory has no pictures, or does not exist.
    assert_eq!(check(evidence.path(), strays.path()), Some(1));
    assert_eq!(
        check(&evidence.path().join("absent"), strays.path()),
        Some(1)
    );

    // A picture in the directory, and none elsewhere.
    let kept = evidence.path().join("companion-screenshots");
    fs::create_dir_all(&kept).expect("a directory");
    fs::write(kept.join("kr-companion-shell-chromium.png"), b"\x89PNG").expect("a picture");
    assert_eq!(check(evidence.path(), strays.path()), Some(0));

    // The same run, with one picture written outside the directory.
    fs::write(
        strays.path().join("kr-companion-settings-webkit.png"),
        b"\x89PNG",
    )
    .expect("a picture");
    assert_eq!(check(evidence.path(), strays.path()), Some(1));
}

/// A line without a comment after its content, and without the space before the comment: the same
/// reading of a trailing ` #` the compared values get.
fn without_comment(line: &str) -> &str {
    line.split(" #").next().unwrap_or_default().trim_end()
}

/// The text of one job of the landing workflow: its header line to the next job's, with the
/// comment lines left out so that a step named only in a comment is not found.
fn job(workflow: &str, name: &str) -> String {
    let lines: Vec<&str> = workflow.lines().collect();
    let header = format!("  {name}:");
    let start = lines
        .iter()
        .position(|line| without_comment(line) == header)
        .unwrap_or_else(|| panic!("the workflow has a {name} job"));
    // A comment line is no job's header, whatever it ends with: a job key below one belongs to the
    // job above it. A header with a comment after its colon is still one, so the job above it ends
    // there.
    let is_job = |line: &str| {
        let line = without_comment(line);
        line.len() > 3
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && !line.trim_start().starts_with('#')
            && line.ends_with(':')
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| is_job(line))
        .map_or(lines.len(), |offset| start + 1 + offset);
    lines[start..end]
        .iter()
        .filter(|line| !line.trim_start().starts_with('#'))
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a line of a step starts the command `tool`: the line, less a step's `- ` and a `run:` key
/// and a `bash` that starts a script, begins with it. A step that only prints the tool's name does
/// not. A line that swallows the command's failure (`|| true`) is not looked for.
fn starts(line: &str, tool: &str) -> bool {
    let line = line.trim();
    let line = line.strip_prefix("- ").unwrap_or(line).trim_start();
    let line = line.strip_prefix("run:").unwrap_or(line).trim_start();
    let line = line.strip_prefix("bash ").unwrap_or(line);
    line.starts_with(tool)
}

/// The steps of a job, each from its `- ` line to the next step's, in the order they run.
fn steps_of(job: &str) -> Vec<String> {
    let lines: Vec<&str> = job.lines().collect();
    let starts_of_steps: Vec<usize> = (0..lines.len())
        .filter(|&index| lines[index].starts_with("      - "))
        .collect();
    starts_of_steps
        .iter()
        .enumerate()
        .map(|(position, &start)| {
            let end = starts_of_steps
                .get(position + 1)
                .copied()
                .unwrap_or(lines.len());
            lines[start..end].join("\n")
        })
        .collect()
}

/// The steps of a job that run `tool`. There is at least one.
fn steps_running(job: &str, tool: &str) -> Vec<String> {
    let running: Vec<String> = steps_of(job)
        .into_iter()
        .filter(|text| text.lines().any(|line| starts(line, tool)))
        .collect();
    assert!(!running.is_empty(), "no step of the job runs {tool}");
    running
}

/// The steps of a job that hold `needle` anywhere, as a step's name or its inputs.
fn steps_holding(job: &str, needle: &str) -> Vec<String> {
    let holding: Vec<String> = steps_of(job)
        .into_iter()
        .filter(|text| text.contains(needle))
        .collect();
    assert!(!holding.is_empty(), "no step of the job holds {needle}");
    holding
}

/// Where in the job's steps the step with this exact `id` stands, if one does.
fn position_of_id(job: &str, id: &str) -> Option<usize> {
    steps_of(job).iter().position(|step| {
        step.lines().any(|line| {
            key_value(line).is_some_and(|(indent, key, value)| {
                indent == 8
                    && key == "id"
                    && value.split(" #").next().unwrap_or_default().trim() == id
            })
        })
    })
}

/// Where in the job's steps the first step that runs `tool` stands.
fn position_of_tool(job: &str, tool: &str) -> Option<usize> {
    steps_of(job)
        .iter()
        .position(|step| step.lines().any(|line| starts(line, tool)))
}

/// Where in the job's steps this step, given whole as `steps_of` gives it, stands.
fn position_of_step(job: &str, step: &str) -> Option<usize> {
    steps_of(job).iter().position(|candidate| candidate == step)
}

/// The command lines a step hands to its shell, each with the white space at both ends taken off:
/// the value of the step's own `run` key, on the key's line or as the block scalar under it, and
/// nothing else of the step. Text under another key (an `env` value, an input) is never run, so a
/// command written there is not one the step runs.
fn run_lines(step: &str) -> Vec<String> {
    let lines: Vec<&str> = step.lines().collect();
    let Some(key) = lines.iter().position(|line| {
        key_value(line).is_some_and(|(indent, key, _)| indent == 8 && key == "run")
    }) else {
        return Vec::new();
    };
    let on_the_key = key_value(lines[key]).map_or("", |(.., value)| value);
    let on_the_key = on_the_key.split(" #").next().unwrap_or_default().trim();
    if !on_the_key.starts_with(['|', '>']) {
        return vec![on_the_key.to_owned()];
    }
    lines[key + 1..]
        .iter()
        .take_while(|line| line.trim().is_empty() || line.len() - line.trim_start().len() > 8)
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// The name a step gives itself, or its first line where it has none.
fn step_name(step: &str) -> String {
    value_at(step, 8, "name")
        .unwrap_or_else(|| step.lines().next().unwrap_or_default().trim().to_owned())
}

/// The two settings that take the symbol tables out of the dev and test profiles.
const STRIP_SETTINGS: [&str; 2] = [
    "CARGO_PROFILE_DEV_STRIP: symbols",
    "CARGO_PROFILE_TEST_STRIP: symbols",
];

/// What is wrong with a job's strip settings: the settings that its own `env` map, where every step
/// that builds has them, lacks, and the steps that name either of them, since a step's own `env`, or
/// a line of its script, would set the profile again for that step alone and the job's lines would
/// still read right. A step is the lines that stand deeper than the job's own keys, so the entries
/// of a job-level `env` written after the steps are not a step's. The cases that hold the settings
/// assert on the two lists.
fn strip_setting_faults(job_text: &str) -> (Vec<&'static str>, Vec<String>) {
    let environment = job_environment(job_text);
    let missing: Vec<&'static str> = STRIP_SETTINGS
        .into_iter()
        .filter(|variable| !environment.iter().any(|line| line == variable))
        .collect();
    let naming: Vec<String> = steps_of(job_text)
        .iter()
        .filter(|step| {
            step.lines().any(|line| {
                let indent = line.len() - line.trim_start().len();
                (indent >= 8 || line.starts_with("      - "))
                    && (line.contains("CARGO_PROFILE_DEV_STRIP")
                        || line.contains("CARGO_PROFILE_TEST_STRIP"))
            })
        })
        .map(|step| step_name(step))
        .collect();
    (missing, naming)
}

/// The command of the macOS job's Test step, which the three test legs share.
const TEST_TOOL: &str = "cargo test --locked ${{ matrix.packages }} --no-fail-fast --";

/// The command that builds the programs a macOS test leg's suites start.
const PROGRAM_BUILD: &str =
    "cargo build --locked --workspace --exclude kr-sync-integration --examples";

/// The entries of the macOS job's matrix, by their `part`: the three legs that divide the
/// workspace's tests between them and the demonstrations.
const MACOS_PARTS: [&str; 4] = ["demonstrations", "tests-1", "tests-2", "tests-3"];

/// The step of the macOS job that builds the programs of the test leg `leg`: the one step that
/// runs [`PROGRAM_BUILD`] under a condition that names this leg, and not the first step that runs
/// the shared command, which belongs to whichever leg comes first.
fn program_build_of(macos: &str, leg: &str) -> String {
    let own = compact(&format!(
        "${{{{ !cancelled() && matrix.part == '{leg}' }}}}"
    ));
    let mut held: Vec<String> = steps_running(macos, PROGRAM_BUILD)
        .into_iter()
        .filter(|step| step_condition(step) == Some(own.clone()))
        .collect();
    assert_eq!(
        held.len(),
        1,
        "one step of the {leg} leg runs {PROGRAM_BUILD}"
    );
    held.remove(0)
}

/// The `part` of each entry of the macOS job's matrix, in sorted order, so that an entry named twice
/// shows twice.
fn sorted_macos_parts(macos: &str) -> Vec<String> {
    let mut parts = legs(macos);
    parts.sort();
    parts
}

/// The value a key has at `indent` in `text`, without the trailing comment, if it has one.
fn value_at(text: &str, indent: usize, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (at, key, value) = key_value(line)?;
        (at == indent && key == name).then(|| {
            value
                .split(" #")
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
    })
}

/// The part of a job that is not its steps: its name, runner, condition and limits, wherever the
/// job's own keys stand, before the steps or after them.
fn header(job: &str) -> String {
    let mut before_steps = true;
    job.lines()
        .filter(|line| {
            if *line == "    steps:" {
                before_steps = false;
                return false;
            }
            before_steps || key_value(line).is_some_and(|(indent, ..)| indent == 4)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The entries of a job's own `env` map, each as its line with the white space at both ends taken
/// off, and nothing else: not the same words under `outputs:`, under a step's `env:` or in another
/// job, not a line commented out, and not what stands deeper than the map's own entries (a map of an
/// entry, a block scalar). The map is the one under the `env` key at the job's own indentation, four
/// spaces, wherever it stands among the job's keys, before the steps or after them; its entries stand
/// at the indentation of its first, and it ends at the next line that is no deeper than the key. A
/// job with no `env` has no entries. An `env` written twice, or with its map on the key's line (flow
/// style, an expression), is not read and panics, so that the case that asks fails and does not pass
/// on part of the map.
fn job_environment(job: &str) -> Vec<String> {
    let lines: Vec<&str> = job.lines().collect();
    let keys: Vec<usize> = (0..lines.len())
        .filter(|&at| {
            key_value(lines[at]).is_some_and(|(indent, key, _)| indent == 4 && key == "env")
        })
        .collect();
    assert!(keys.len() <= 1, "the job has its env twice");
    let Some(&key) = keys.first() else {
        return Vec::new();
    };
    let on_the_key = key_value(lines[key]).map_or("", |(.., value)| value);
    assert!(
        on_the_key
            .split(" #")
            .next()
            .unwrap_or_default()
            .trim()
            .is_empty(),
        "the job's env is not a block map: {}",
        lines[key].trim()
    );
    let mut entries_at = None;
    let mut entries = Vec::new();
    for line in &lines[key + 1..] {
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent <= 4 {
            break;
        }
        let own = *entries_at.get_or_insert(indent);
        if indent < own {
            break;
        }
        if indent == own {
            entries.push(text.to_owned());
        }
    }
    entries
}

/// Two settings, each under a map of a job's keys at `indent`, as a job's `env` holds them.
fn settings_at(indent: usize) -> String {
    let pad = " ".repeat(indent);
    format!("{pad}CARGO_PROFILE_DEV_STRIP: symbols\n{pad}CARGO_PROFILE_TEST_STRIP: symbols\n")
}

/// Whether the `rust` job of a sample workflow sets `variable` in its own environment, read as the
/// cases that hold a setting read it. The sample's `rust` job holds `keys` among its own keys and
/// `after` after its steps; the job beside it always has both settings in its own `env`.
fn rust_job_sets(keys: &str, step: &str, after: &str, variable: &str) -> bool {
    let workflow = format!(
        "jobs:\n  rust:\n    name: rust\n{keys}    steps:\n      - run: cargo test\n{step}{after}  other:\n    name: other\n    env:\n{}    steps:\n      - run: cargo test\n",
        settings_at(6)
    );
    job_environment(&job(&workflow, "rust"))
        .iter()
        .any(|line| line == variable)
}

/// What the reader of a job's environment finds: the settings in the job's own `env` map, wherever
/// the job's keys stand, and no line of another map that has the same words.
#[test]
fn the_reader_of_a_jobs_environment_reads_its_own_env_map_and_nothing_else() {
    let dev = "CARGO_PROFILE_DEV_STRIP: symbols";
    let test = "CARGO_PROFILE_TEST_STRIP: symbols";
    let samples: Vec<(&str, String, String, String, [bool; 2])> = vec![
        // The workflow that has the two lines under `outputs:` in place of `env:`.
        (
            "under outputs",
            format!("    outputs:\n{}", settings_at(6)),
            String::new(),
            String::new(),
            [false; 2],
        ),
        // The two lines in a step's own `env`.
        (
            "under a step's env",
            String::new(),
            format!("        env:\n{}", settings_at(10)),
            String::new(),
            [false; 2],
        ),
        // No `env` in the job: the job beside it has the lines and the job read does not.
        (
            "in another job",
            String::new(),
            String::new(),
            String::new(),
            [false; 2],
        ),
        // One level deeper than the map's own entries.
        (
            "one level deeper",
            format!("    env:\n      OTHER:\n{}", settings_at(8)),
            String::new(),
            String::new(),
            [false; 2],
        ),
        // The true form.
        (
            "in env",
            format!("    env:\n{}", settings_at(6)),
            String::new(),
            String::new(),
            [true; 2],
        ),
        // Only the first of the two.
        (
            "one of two",
            "    env:\n      CARGO_PROFILE_DEV_STRIP: symbols\n".to_owned(),
            String::new(),
            String::new(),
            [true, false],
        ),
        // The job's own key after its steps.
        (
            "in env after the steps",
            String::new(),
            String::new(),
            format!("    env:\n{}", settings_at(6)),
            [true; 2],
        ),
        // A blank line and an entry of another name inside the map.
        (
            "among other entries",
            format!("    env:\n      FIRST: \"1\"\n\n{}", settings_at(6)),
            String::new(),
            String::new(),
            [true; 2],
        ),
    ];
    let mut wrong = Vec::new();
    for (name, keys, step, after, expected) in samples {
        for (variable, expected) in [dev, test].into_iter().zip(expected) {
            let found = rust_job_sets(&keys, &step, &after, variable);
            if found != expected {
                wrong.push(format!(
                    "{name}: {variable}: read as set = {found}, should be {expected}"
                ));
            }
        }
    }
    // The landing workflow as it stands, and with its rust job's `env:` written as `outputs:`.
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let moved = landing.replacen(
        "    env:\n      CARGO_PROFILE_DEV_STRIP",
        "    outputs:\n      CARGO_PROFILE_DEV_STRIP",
        1,
    );
    assert_ne!(
        moved, landing,
        "the landing workflow has no rust job with its settings in env"
    );
    for variable in [dev, test] {
        for (name, text, expected) in [
            ("the landing workflow", &landing, true),
            ("the landing workflow with outputs", &moved, false),
        ] {
            let found = job_environment(&job(text, "rust"))
                .iter()
                .any(|line| line == variable);
            if found != expected {
                wrong.push(format!(
                    "{name}: {variable}: read as set = {found}, should be {expected}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "the reader is wrong for:\n{}",
        wrong.join("\n")
    );
    // A comment line stands where it will in the map, and a line commented out is no entry. The job
    // text the cases read has its comment lines left out already; this reads them as they stand.
    let commented = "  rust:\n    env:\n      # why\n      # CARGO_PROFILE_TEST_STRIP: symbols\n      CARGO_PROFILE_DEV_STRIP: symbols\n    # between\n    steps:\n      - run: cargo test\n";
    assert_eq!(job_environment(commented), [dev]);
    assert!(job_environment("  rust:\n    env: # none yet\n    steps:\n").is_empty());
}

/// A job that has `env` twice is not a workflow the runner takes, and its first map or its last
/// would be a guess: the reader does not guess.
#[test]
#[should_panic(expected = "has its env twice")]
fn the_reader_of_a_jobs_environment_refuses_an_env_written_twice() {
    job_environment(&format!(
        "  rust:\n    env:\n{}    env:\n      OTHER: \"1\"\n    steps:\n",
        settings_at(6)
    ));
}

/// A map in flow style, or an expression, on the key's line is not read, and so is not passed.
#[test]
#[should_panic(expected = "is not a block map")]
fn the_reader_of_a_jobs_environment_refuses_a_flow_style_map() {
    job_environment(
        "  rust:\n    env: { CARGO_PROFILE_DEV_STRIP: symbols, CARGO_PROFILE_TEST_STRIP: symbols }\n    steps:\n",
    );
}

/// A step, or a job's header, that a run skips or lets fail without failing the job: the way a step
/// is kept in the workflow and made to do nothing. A trailing comment, the spaces inside a
/// condition, quotes around the key and spaces before its colon do not hide it, and any
/// `continue-on-error` that is not the plain `false` counts.
fn is_disabled(text: &str) -> bool {
    text.lines().any(|line| {
        let Some((_, key, value)) = key_value(line) else {
            return false;
        };
        let value = compact(value.split(" #").next().unwrap_or_default());
        (key == "if" && (value == "false" || value == "${{false}}"))
            || (key == "continue-on-error" && value != "false")
    })
}

/// A condition without the spaces it is written with, so that how it is spaced does not matter.
/// The spaces inside a quoted string are part of the string, and stay.
fn compact(condition: &str) -> String {
    let mut quoted = false;
    condition
        .chars()
        .filter(|c| {
            if *c == '\'' {
                quoted = !quoted;
                return true;
            }
            quoted || !c.is_whitespace()
        })
        .collect()
}

/// A line of the workflow that reads `key: value`: how far in the key stands, counting the `- ` that
/// starts a step as indentation, the key without its quotes and the spaces before its colon, and
/// the rest of the line.
fn key_value(line: &str) -> Option<(usize, String, &str)> {
    let rest = line.trim_start();
    let indent = line.len() - rest.len();
    let (extra, rest) = match rest.strip_prefix("- ") {
        Some(after) => (
            2 + after.len() - after.trim_start().len(),
            after.trim_start(),
        ),
        None => (0, rest),
    };
    let (key, value) = rest.split_once(':')?;
    let key = key.trim().trim_matches(['\'', '"']);
    Some((indent + extra, key.to_owned(), value))
}

/// The `if` that the keys at `indent` carry in `text`, without the spaces and the trailing comment.
/// A step with none runs whenever its job does.
fn own_condition(text: &str, indent: usize) -> Option<String> {
    text.lines().find_map(|line| {
        let (at, key, value) = key_value(line)?;
        (at == indent && key == "if").then(|| compact(value.split(" #").next().unwrap_or_default()))
    })
}

/// The condition a job gives itself, if it has one.
fn job_condition(job: &str) -> Option<String> {
    own_condition(&header(job), 4)
}

/// The condition a step gives itself, if it has one.
fn step_condition(step: &str) -> Option<String> {
    own_condition(step, 8)
}

/// The steps a condition reads the outcome of (`steps.desktop-build.outcome`).
fn steps_named(condition: &str) -> Vec<String> {
    condition
        .split("steps.")
        .skip(1)
        .map(|after| {
            after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect()
        })
        .collect()
}

/// The matrix leg a condition names, if it names one: `matrix.part == 'second'` names that leg, and
/// `startsWith(matrix.part, 'tests')` every leg whose part begins so. The flag is true for the
/// second form.
fn leg_named(condition: &str) -> Option<(String, bool)> {
    let compacted = compact(condition);
    let (after, prefix) = match compacted.split_once("matrix.part=='") {
        Some((_, after)) => (after.to_owned(), false),
        None => (
            compacted
                .split_once("startsWith(matrix.part,'")?
                .1
                .to_owned(),
            true,
        ),
    };
    Some((after.split('\'').next()?.to_owned(), prefix))
}

/// The `part` of each leg that the job's matrix includes: the line after a `- name:` entry.
fn legs(job: &str) -> Vec<String> {
    let lines: Vec<&str> = job.lines().collect();
    lines
        .windows(2)
        .filter(|pair| pair[0].trim_start().starts_with("- name:"))
        .filter_map(|pair| pair[1].trim().strip_prefix("part:"))
        .map(|part| part.trim().to_owned())
        .collect()
}

/// The lines of a workflow's `on:` block, past blank lines and comments, up to its next top-level
/// key.
fn trigger_lines(workflow: &str) -> Vec<&str> {
    workflow
        .lines()
        .skip_while(|line| *line != "on:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with([' ', '#']))
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .collect()
}

/// The jobs a table of the conformance document's classes names, in backticks in its second column.
fn documented_jobs(document: &str) -> Vec<String> {
    let table: Vec<&str> = document
        .lines()
        .skip_while(|line| !line.starts_with("| Class | Job |"))
        .take_while(|line| line.starts_with('|'))
        .skip(2)
        .collect();
    assert!(!table.is_empty(), "the document has the table of classes");
    let mut jobs: Vec<String> = table
        .iter()
        .flat_map(|row| {
            row.split('|')
                .nth(2)
                .unwrap_or_default()
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    jobs.sort();
    jobs.dedup();
    jobs
}

/// A class of test section 21 names, and what holds it in the workflow.
struct ClassOfTest {
    class: &'static str,
    job: &'static str,
    /// What the job's runner line holds, or its matrix.
    runner: &'static [&'static str],
    /// The job's `runs-on`, as the workflow writes it.
    runs_on: &'static str,
    /// The condition the job runs under, as the workflow writes it. `None` is a job that always
    /// runs.
    job_when: Option<&'static str>,
    /// What one step of the job runs.
    tool: &'static str,
    /// The condition each step that runs the tool carries, as the workflow writes it. `None` is a
    /// step that runs whenever its job does.
    when: Option<&'static str>,
}

const CLASSES: [ClassOfTest; 12] = [
    ClassOfTest {
        class: "browser behaviour, on both kinds of runner",
        job: "companion-e2e",
        runner: &["ubuntu-24.04", "macos-15"],
        runs_on: "${{ matrix.os }}",
        job_when: None,
        tool: "pnpm -C apps/companion run e2e",
        when: None,
    },
    ClassOfTest {
        class: "native macOS controls",
        job: "companion",
        runner: &["macos-15"],
        runs_on: "${{ matrix.os }}",
        job_when: None,
        tool: "scripts/desktop-controls-macos.sh",
        when: Some(
            "${{ !cancelled() && runner.os == 'macOS' && steps.desktop-build.outcome == 'success' }}",
        ),
    },
    ClassOfTest {
        class: "the iOS Simulator, with Xcode",
        job: "ios",
        runner: &["runs-on: macos-15"],
        runs_on: "macos-15",
        job_when: Some("github.event_name != 'workflow_dispatch' || inputs.macos || inputs.ios"),
        tool: "scripts/ios-app-launch.sh",
        when: None,
    },
    ClassOfTest {
        class: "an Android emulator",
        job: "android-app",
        runner: &["runs-on: ubuntu-24.04"],
        runs_on: "ubuntu-24.04",
        job_when: None,
        tool: "scripts/android-app-launch.sh",
        when: None,
    },
    ClassOfTest {
        class: "a Windows machine's release build of the desktop application",
        job: "windows",
        runner: &["runs-on: windows-2025"],
        runs_on: "windows-2025",
        job_when: None,
        tool: "cargo build --locked -p companion-tauri --release",
        when: Some("${{ !cancelled() && matrix.part == 'first' }}"),
    },
    ClassOfTest {
        class: "the Tauri desktop application in a real window, on Windows",
        job: "windows",
        runner: &["runs-on: windows-2025"],
        runs_on: "windows-2025",
        job_when: None,
        tool: "cargo test --locked -p companion-tauri --test host_events",
        when: Some("${{ !cancelled() && matrix.part == 'second' }}"),
    },
    ClassOfTest {
        class: "the real-worker host tests, on a native Windows machine",
        job: "windows",
        runner: &["runs-on: windows-2025"],
        runs_on: "windows-2025",
        job_when: None,
        tool: "cargo test --locked -p kr-worker --test host",
        when: Some("${{ !cancelled() && matrix.part == 'second' }}"),
    },
    ClassOfTest {
        class: "the Tauri desktop application's native backend, on both kinds of unix runner",
        job: "companion",
        runner: &["ubuntu-24.04", "macos-15"],
        runs_on: "${{ matrix.os }}",
        job_when: None,
        tool: "cargo test --locked -p companion-tauri -p kr-client",
        when: None,
    },
    ClassOfTest {
        class: "a Linux machine, the packages no further job lists",
        job: "rust",
        runner: &["runs-on: ubuntu-24.04"],
        runs_on: "ubuntu-24.04",
        job_when: None,
        // The step's command line to the first package of its list: the list is the `rust` job's
        // own, as `-p` words, and `scripts/check-linux-test-division.py` holds the three Linux
        // lists to the workspace's members.
        tool: RUST_TEST_TOOL,
        when: None,
    },
    ClassOfTest {
        class: "a Linux machine, the controller",
        job: "rust-tests",
        runner: &["runs-on: ubuntu-24.04"],
        runs_on: "ubuntu-24.04",
        job_when: None,
        tool: LINUX_TEST_TOOL,
        when: Some("${{ matrix.part == 'tests-2' }}"),
    },
    ClassOfTest {
        class: "a Linux machine, the command line and the worker",
        job: "rust-tests",
        runner: &["runs-on: ubuntu-24.04"],
        runs_on: "ubuntu-24.04",
        job_when: None,
        tool: LINUX_TEST_TOOL,
        when: Some("${{ matrix.part == 'tests-3' }}"),
    },
    ClassOfTest {
        class: "a macOS machine",
        job: "macos",
        runner: &["runs-on: macos-15"],
        runs_on: "macos-15",
        job_when: Some("github.event_name != 'workflow_dispatch' || inputs.macos"),
        // The step's command line to the `--` that ends the cargo flags, so that the step that runs
        // each leg's packages holds the class and not a step that starts with the same words. The
        // packages are the matrix entry's, and `scripts/check-macos-test-division.py` holds the three
        // legs' lists to the workspace's members less one.
        tool: "cargo test --locked ${{ matrix.packages }} --no-fail-fast --",
        when: Some("${{ !cancelled() && startsWith(matrix.part, 'tests') }}"),
    },
];

/// KR-REQ-21.01 and KR-REQ-27.02, the part a workflow can hold: each class of test section 21
/// names has a job in the landing workflow that runs its tool on a runner that has it, by a step
/// that is not disabled and that runs under the condition the workflow gives it, with the matrix
/// leg that condition names still in the matrix: Playwright for browser behaviour, the operating
/// system's own tooling for native controls and for the iOS Simulator on macOS, an Android
/// emulator for the Android phone, the Tauri desktop application's native backend on Linux and
/// macOS, its release build and its window on Windows, the real-worker host suite on a native
/// Windows machine, and the workspace's tests on a hosted Linux and macOS machine (the macOS job
/// divides the workspace's packages between three legs, leaving out one, and skips named cases). A step whose condition is never true, or true on
/// one kind of runner when its class names both, or whose leg is gone from the matrix, runs on no
/// runner and fails the case. The Windows job runs many more test steps than the two this case
/// holds. The conformance document's table names the same jobs. Physical devices are the person's
/// own and no workflow starts them.
#[test]
fn each_class_of_test_has_a_job_that_runs_its_tool_on_a_runner_that_has_it() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    for ClassOfTest {
        class,
        job: name,
        runner,
        runs_on,
        job_when,
        tool,
        when,
    } in CLASSES
    {
        assert!(
            jobs_of(&workflow).iter().any(|known| known == name),
            "{class}: the landing workflow has no {name} job"
        );
        let text = job(&workflow, name);
        assert!(
            !is_disabled(&header(&text)),
            "{class}: the {name} job is disabled or lets its failure pass"
        );
        assert_eq!(
            job_condition(&text),
            job_when.map(compact),
            "{class}: the {name} job runs under a condition other than {job_when:?}"
        );
        assert_eq!(
            value_at(&text, 4, "runs-on").map(|runner| compact(&runner)),
            Some(compact(runs_on)),
            "{class}: the {name} job runs on a runner other than {runs_on}"
        );
        assert!(
            text.lines()
                .all(|line| key_value(line).is_none_or(|(_, key, _)| key != "exclude")),
            "{class}: the {name} job's matrix leaves a leg out"
        );
        assert!(
            header(&text)
                .lines()
                .all(|line| key_value(line)
                    .is_none_or(|(indent, key, _)| indent != 4 || key != "needs")),
            "{class}: the {name} job waits for another, which can leave it skipped"
        );
        for expected in runner {
            assert!(
                text.contains(expected),
                "{class}: the {name} job has no {expected}"
            );
        }
        assert!(
            steps_of(&text)
                .iter()
                .any(|step| step.lines().any(|line| starts(line, tool))),
            "{class}: no step of the {name} job runs {tool}"
        );
        // The two legs of the Linux matrix job each have a Test step of their own, with the same
        // command: the class holds the one that runs on the leg its condition names.
        let steps = steps_running(&text, tool);
        let steps: Vec<String> = match when.and_then(leg_named) {
            Some((leg, false)) if name == "rust-tests" => steps
                .into_iter()
                .filter(|step| runs_on_leg(step, &leg))
                .collect(),
            _ => steps,
        };
        assert!(
            !steps.is_empty(),
            "{class}: no step of the {name} job runs {tool} on the leg the class names"
        );
        for held in steps {
            assert!(
                !is_disabled(&held),
                "{class}: a step that runs {tool} is disabled"
            );
            assert_eq!(
                step_condition(&held),
                when.map(compact),
                "{class}: a step that runs {tool} runs under a condition other than {when:?}"
            );
            if let Some((leg, prefix)) = when.and_then(leg_named) {
                assert!(
                    legs(&text).iter().any(|part| if prefix {
                        part.starts_with(&leg)
                    } else {
                        *part == leg
                    }),
                    "{class}: the {name} job's matrix has no {leg} leg, so a step that runs {tool} \
                     never runs"
                );
            }
            // A step the condition reads the outcome of is a step of the job that runs, and runs.
            for id in when.map(steps_named).unwrap_or_default() {
                let Some(at) = position_of_id(&text, &id) else {
                    panic!(
                        "{class}: no step of the {name} job has the id {id}, whose outcome decides \
                         whether the step that runs {tool} runs"
                    );
                };
                let named = &steps_of(&text)[at];
                assert!(
                    !is_disabled(named) && step_condition(named).is_none(),
                    "{class}: the step {id}, whose outcome decides whether the step that runs \
                     {tool} runs, is disabled or does not always run"
                );
                assert!(
                    position_of_tool(&text, tool).is_some_and(|tool_at| at < tool_at),
                    "{class}: the step {id} comes after the step that runs {tool}, which reads \
                     its outcome"
                );
            }
        }
    }

    // The macOS job's three test legs hold the workspace's packages once between them: the matrix
    // has exactly the four legs it is meant to have (the case for that follows this one), and the
    // checks of the division run in one step, not disabled, under the Test step's own condition and
    // before the Test step, so that removing a leg or the checks cannot leave packages that run in
    // no leg and still pass.
    let macos = job(&workflow, "macos");
    let test_tool = TEST_TOOL;
    for tool in [
        "python3 scripts/check-macos-test-division.py self-test",
        "python3 scripts/check-macos-test-division.py check --locked",
        "python3 scripts/check-macos-test-division.py features",
    ] {
        let held = steps_running(&macos, tool);
        assert_eq!(held.len(), 1, "one step of the macos job runs {tool}");
        assert!(
            !is_disabled(&held[0]),
            "the step that runs {tool} is disabled"
        );
        assert_eq!(
            step_condition(&held[0]),
            Some(compact(
                "${{ !cancelled() && startsWith(matrix.part, 'tests') }}"
            )),
            "the step that runs {tool} does not run under the Test step's condition"
        );
        assert!(
            position_of_tool(&macos, tool)
                .zip(position_of_tool(&macos, test_tool))
                .is_some_and(|(check, test)| check < test),
            "the step that runs {tool} comes after the Test step"
        );
    }

    // Each leg builds each program that its suites start and that its own Test step does not build
    // (a Test step builds the programs of the packages it names, and no others), before the Test
    // step, by the form that gives them the features of the whole workspace's one step: every
    // member's development dependencies (`--workspace --examples`), and each program named, so
    // that one a missing feature leaves out fails the step.
    for (leg, programs) in [
        // The worker, the plugin host and the Codex stand-ins are the controller's suites' and
        // the forwarder is the gateway suites'.
        (
            "tests-1",
            &[
                "--bin kr-worker ",
                "--bin kr-plugin-host ",
                "--bin codex-stand-in ",
                "--bin codex-stand-in-newer ",
                "--bin kr-hook ",
            ][..],
        ),
        // The update harness of `kr-cli` takes the plugin host and the description process from
        // beside its test program, with the forwarder, the worker and the held controller.
        (
            "tests-2",
            &[
                "--bin kr-controller ",
                "--bin kr-controller-held ",
                "--bin kr-stub-inference ",
                "--bin kr-hook ",
                "--bin kr-manager-stand-in ",
                "--bin kr-plugin-host ",
                "--bin kr-describe-inference ",
            ][..],
        ),
        // The third leg's packages come from both of the others, so it builds the programs of both.
        (
            "tests-3",
            &[
                "--bin kr-worker ",
                "--bin kr-plugin-host ",
                "--bin codex-stand-in ",
                "--bin codex-stand-in-newer ",
                "--bin kr-controller ",
                "--bin kr-controller-held ",
                "--bin kr-stub-inference ",
                "--bin kr-hook ",
                "--bin kr-manager-stand-in ",
            ][..],
        ),
    ] {
        let build = program_build_of(&macos, leg);
        assert!(
            !is_disabled(&build),
            "the {leg} leg's program build is disabled"
        );
        // Each flag ends in a space, so that a name that begins another is not taken for it.
        let words = format!(
            "{} ",
            build.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        for program in programs {
            assert!(
                words.contains(program),
                "the {leg} leg's program build does not have {}",
                program.trim_end()
            );
        }
        assert!(
            !words.contains(" --features ") && !words.contains(" -p "),
            "the {leg} leg's program build narrows the features or the packages the form gives"
        );
    }

    // The landing workflow runs on every push to main and on every pull request, with no filter
    // that leaves a change out, and by hand: the first four lines of its `on:` block are these
    // exactly, and what follows them is the manual run's inputs.
    let triggers = trigger_lines(&workflow);
    assert_eq!(
        triggers.get(..4),
        Some(
            &[
                "  push:",
                "    branches: [\"main\"]",
                "  pull_request:",
                "  workflow_dispatch:",
            ][..]
        ),
        "the landing workflow does not run on a push to main, a pull request without a filter and \
         by hand, as its first triggers"
    );
    assert!(
        triggers[4..].iter().all(|line| line.starts_with("    ")),
        "the landing workflow has a trigger besides push, pull_request and workflow_dispatch"
    );

    // KR-REQ-27.03: what each of the jobs that drive a device or a browser keeps, and what refuses
    // a run that kept nothing.
    let companion = job(&workflow, "companion");
    let browsers = job(&workflow, "companion-e2e");
    for (name, text) in [("companion", &companion), ("companion-e2e", &browsers)] {
        assert!(
            !is_disabled(&header(text)),
            "the {name} job is disabled or lets its failure pass"
        );
        // Both runners on every push and pull request: a manual run started with the macOS jobs
        // turned off may leave the macOS leg out, and nothing else may.
        let runners = value_at(text, 8, "os")
            .map(|runners| compact(&runners))
            .unwrap_or_else(|| panic!("the {name} job's matrix names its runners"));
        assert_eq!(
            runners,
            compact(
                "${{ fromJSON(github.event_name == 'workflow_dispatch' && !inputs.macos && \
                 '[\"ubuntu-24.04\"]' || '[\"ubuntu-24.04\", \"macos-15\"]') }}"
            ),
            "the {name} job's matrix takes both runners on every run but a manual one without macOS"
        );
    }
    // Every shard of the browser run holds the evidence check over its own pictures, so that a
    // shard that drove no browser fails and no other shard stands for it.
    let guards = steps_running(&browsers, "scripts/check-test-evidence.sh");
    assert!(
        !guards.is_empty(),
        "the browser shards run no evidence check"
    );
    for guard in guards {
        assert!(!is_disabled(&guard), "the evidence check is disabled");
        assert_eq!(
            step_condition(&guard),
            None,
            "the evidence check does not run on every runner of the matrix"
        );
    }
    for (job_name, first, artefact, path, writer, first_try, empty) in [
        (
            "companion",
            "Keep the desktop controls' evidence",
            "companion-evidence-",
            "${{ env.KR_TEST_ARTIFACTS_DIR }}",
            "scripts/desktop-controls-macos.sh",
            // The desktop controls write on the macOS leg alone, and always write their picture.
            "${{ !cancelled() && runner.os == 'macOS' }}",
            "error",
        ),
        (
            // The Linux leg keeps what the native backend's tests append, which is written only
            // where a wait was slow, so an empty directory is no failure there.
            "companion",
            "Keep the native backend's evidence",
            "companion-evidence-",
            "${{ env.KR_TEST_ARTIFACTS_DIR }}",
            "cargo test --locked -p companion-tauri -p kr-client",
            "${{ !cancelled() && runner.os == 'Linux' }}",
            "ignore",
        ),
        (
            "companion-e2e",
            "Keep the end-to-end evidence",
            "companion-e2e-evidence-",
            "${{ env.KR_TEST_ARTIFACTS_DIR }}",
            "pnpm -C apps/companion run e2e",
            "${{ !cancelled() }}",
            "error",
        ),
        (
            "android-app",
            "Keep the Android evidence",
            "test-evidence-android",
            "${{ env.KR_TEST_ARTIFACTS_DIR }}",
            "scripts/android-app-launch.sh",
            "${{ !cancelled() }}",
            "error",
        ),
        (
            "ios",
            "Keep the iOS evidence",
            "test-evidence-ios",
            "${{ env.KR_TEST_ARTIFACTS_DIR }}",
            "scripts/ios-app-launch.sh",
            "${{ !cancelled() }}",
            "error",
        ),
    ] {
        let text = job(&workflow, job_name);
        assert!(
            !is_disabled(&header(&text)),
            "the {job_name} job is disabled or lets its failure pass"
        );
        // The first try and the second one: the form of both is held for every upload by the case
        // below; this one holds what these jobs' evidence needs of each.
        let second_name = format!("{first}, second try");
        let uploads: Vec<String> = steps_of(&text)
            .into_iter()
            .filter(|step| {
                value_at(step, 8, "uses").is_some()
                    && value_at(step, 8, "name")
                        .is_some_and(|name| name == first || name == second_name)
            })
            .collect();
        assert_eq!(
            uploads.len(),
            2,
            "the {job_name} job's upload {first:?} is not a first try and a second one"
        );
        let id = value_at(&uploads[0], 8, "id")
            .unwrap_or_else(|| panic!("the first try of {artefact} has no id"));
        for (upload, second) in uploads.iter().zip([false, true]) {
            assert!(
                value_at(upload, 10, "name").is_some_and(|kept| kept.starts_with(artefact)),
                "the {job_name} job's upload {first:?} keeps an artifact other than {artefact}"
            );
            assert_eq!(
                value_at(upload, 10, "if-no-files-found").as_deref(),
                Some(empty),
                "the {job_name} job's upload of {artefact} does not do what it should where it kept nothing"
            );
            // The first try lets its failure pass to the second, and nothing else is disabled.
            assert!(
                if second {
                    !is_disabled(upload)
                } else {
                    value_at(upload, 8, "continue-on-error").as_deref() == Some("true")
                        && !is_disabled(&upload.replace("continue-on-error: true", ""))
                },
                "the {job_name} job's upload of {artefact} is disabled or lets its failure pass"
            );
            assert_eq!(
                step_condition(upload),
                Some(compact(&if second {
                    format!("${{{{ !cancelled() && steps.{id}.outcome == 'failure' }}}}")
                } else {
                    first_try.to_owned()
                })),
                "the {job_name} job's upload of {artefact} does not run on every runner that has \
                 something to keep, whether the job passed or failed"
            );
            assert!(
                !upload.contains("retention-days"),
                "the {job_name} job's upload of {artefact} sets a retention of its own, which \
                 can keep the evidence for less than the repository's default"
            );
            // After the step that writes last, or the upload leaves that step's files behind.
            let placed = steps_of(&text)
                .iter()
                .position(|step| value_at(step, 8, "name").is_some_and(|name| name == first))
                .expect("the upload is a step of the job");
            assert!(
                position_of_tool(&text, writer).is_some_and(|written| written < placed),
                "the {job_name} job's upload of {artefact} comes before the step that runs \
                 {writer}, which writes after it"
            );
            // The action that uploads, and the directory it uploads: the one the tests write to.
            assert!(
                value_at(upload, 8, "uses")
                    .is_some_and(|action| action.starts_with("actions/upload-artifact@")),
                "the {job_name} job's upload of {artefact} is not made by the upload action"
            );
            assert_eq!(
                value_at(upload, 10, "path").map(|found| compact(&found)),
                Some(compact(path)),
                "the {job_name} job's upload of {artefact} keeps a directory other than {path}"
            );
        }
    }

    // The conformance document's table of classes names the jobs the test above holds, and only
    // them.
    let document = fs::read_to_string(repository().join("docs/conformance/README.md"))
        .expect("the conformance document");
    let mut held: Vec<String> = CLASSES.iter().map(|class| class.job.to_owned()).collect();
    held.sort();
    held.dedup();
    assert_eq!(
        documented_jobs(&document),
        held,
        "the conformance document's table of classes names the jobs the workflow's test holds"
    );
}

/// KR-REQ-21.01, the browser tests in shards: the job that holds the four shards of each system to
/// the whole list is part of the gate and never reads as skipped where the shards ran. It waits
/// for the shard job, it runs whenever the run is not cancelled (a failed, skipped or cancelled
/// leg of the shard job does not skip it), it takes the systems that the shards take, with no leg
/// taken out of its matrix or added to it, and reads the records of each on the Linux runner, it
/// has a limit of its own, it downloads the artifacts of its own system's shards into the
/// directory that the check reads, under the prefix of the names that the shards upload, it holds
/// the shards to the whole list for the number of shards that the shard job divides by, and both
/// of its steps that do so (the check and the last step) are switched on and hold their commands
/// whole, the last step failing the job when a leg of the shard job did not succeed.
#[test]
fn the_check_of_the_browser_shards_runs_unless_the_run_is_cancelled_and_fails_with_a_leg_that_did_not_succeed()
 {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let shards = job(&workflow, "companion-e2e");
    let check = job(&workflow, "companion-e2e-check");
    let head = header(&check);
    assert!(
        !is_disabled(&head),
        "the check of the shards is disabled or lets its failure pass"
    );
    assert_eq!(
        value_at(&head, 4, "needs").as_deref(),
        Some("companion-e2e"),
        "the check of the shards does not wait for the shard job"
    );
    assert_eq!(
        job_condition(&check),
        Some(compact("${{ !cancelled() }}")),
        "the check of the shards runs under a condition that a failed or skipped shard can make false"
    );
    assert_eq!(
        value_at(&check, 8, "os").map(|runners| compact(&runners)),
        value_at(&shards, 8, "os").map(|runners| compact(&runners)),
        "the check of the shards takes other systems than the shards do"
    );
    // Each leg reads the records of its system and runs on Linux, so that a macOS leg never waits
    // for a macOS runner after the last macOS shard has ended.
    assert_eq!(
        value_at(&head, 4, "runs-on").as_deref(),
        Some("ubuntu-24.04"),
        "the check of the shards does not run on the Linux runner for both systems"
    );
    assert!(
        value_at(&head, 4, "timeout-minutes").is_some(),
        "the check of the shards has no limit of its own"
    );
    assert_eq!(
        value_at(&shards, 8, "shard").map(|numbers| compact(&numbers)),
        Some(compact("[1, 2, 3, 4]")),
        "the shard job does not run the four shards that the check divides by"
    );
    for step in steps_running(&shards, "pnpm -C apps/companion run e2e") {
        assert!(
            step.contains("--shard=${{ matrix.shard }}/4 "),
            "the browser run is not given its shard of four"
        );
    }
    // No leg of the matrix is taken out or added to: the legs are the shard job's systems.
    for key in ["exclude", "include"] {
        assert!(
            !head
                .lines()
                .filter_map(key_value)
                .any(|(_, name, _)| name == key),
            "the check of the shards has `{key}` in its strategy, which takes a leg out of its matrix or adds one"
        );
    }
    // The leg's system is the one whose shards it downloads and reads: the artifacts' pattern, the
    // check's prefix and the names that the shards upload under all stand on the leg's own `os`,
    // and the directory that the artifacts go into is the one the check reads.
    let downloads = steps_holding(&check, "actions/download-artifact@");
    assert_eq!(
        downloads.len(),
        1,
        "the check of the shards does not download the shards' artifacts in one step"
    );
    let download = &downloads[0];
    assert!(
        !is_disabled(download),
        "the step that downloads the shards' artifacts is disabled or lets its failure pass"
    );
    assert_eq!(
        step_condition(download),
        Some(compact("${{ !cancelled() }}")),
        "the step that downloads the shards' artifacts does not run whenever the run is not cancelled"
    );
    let pattern = value_at(download, 10, "pattern")
        .expect("the step that downloads the shards' artifacts names a pattern");
    let directory = value_at(download, 10, "path")
        .expect("the step that downloads the shards' artifacts names a path");
    let stem = pattern
        .strip_suffix('*')
        .expect("the pattern of the shards' artifacts ends in the shard's number and attempt");
    assert_eq!(
        stem, "companion-e2e-evidence-${{ matrix.os }}-",
        "the check of the shards does not download the artifacts of its own system's shards"
    );
    let uploaded = format!("{stem}${{{{ matrix.shard }}}}-${{{{ github.run_attempt }}}}");
    for upload in steps_holding(&shards, "actions/upload-artifact@") {
        assert_eq!(
            value_at(&upload, 10, "name"),
            Some(uploaded.clone()),
            "a shard keeps its evidence under a name that the check does not read"
        );
    }
    // The check's command, whole: a line before it that ends the step, or text after it that
    // swallows its failure, is another command.
    let checking = steps_running(&check, "python3 -I -B scripts/check-e2e-shards.py check");
    assert_eq!(
        checking.len(),
        1,
        "the check of the shards has not one step that holds the shards to the whole list"
    );
    let command = vec![
        "python3 -I -B scripts/check-e2e-shards.py check \\".to_owned(),
        format!("--directory {directory} \\"),
        format!("--prefix \"{stem}\" \\"),
        "--shards 4".to_owned(),
    ];
    for step in checking {
        assert!(
            !is_disabled(&step),
            "the step that holds the shards to the whole list is disabled or lets its failure pass"
        );
        assert_eq!(
            step_condition(&step),
            Some(compact("${{ !cancelled() }}")),
            "the check of the shards does not run whenever the run is not cancelled"
        );
        assert_eq!(
            value_at(&step, 8, "shell"),
            None,
            "the step that holds the shards to the whole list names a shell, which can drop its failure"
        );
        assert_eq!(
            run_lines(&step),
            command,
            "the command that holds the shards to the whole list is not the check over the downloaded artifacts, for the system's prefix and four shards, alone"
        );
    }
    let last = steps_of(&check)
        .pop()
        .expect("the check of the shards has steps");
    assert!(
        !is_disabled(&last),
        "the last step of the check of the shards is disabled or lets its failure pass"
    );
    assert_eq!(
        step_condition(&last),
        Some(compact(
            "${{ !cancelled() && needs.companion-e2e.result != 'success' }}"
        )),
        "the last step of the check of the shards does not fail it where a shard did not succeed"
    );
    assert_eq!(
        value_at(&last, 8, "shell"),
        None,
        "the last step of the check of the shards names a shell, which can drop its failure"
    );
    assert_eq!(
        run_lines(&last),
        [
            "echo \"::error::the shards of the browser tests ended with ${{ needs.companion-e2e.result }}\"",
            "exit 1",
        ],
        "the last step of the check of the shards does not say so and fail, as its two lines"
    );
}

/// KR-REQ-21.01, the browser tests in shards: the whole list of the cases of a system is made on
/// that system, by shard 1 of it, before the browser run, and kept in the evidence that the check
/// reads it from, as the file that the script names. The check job makes no list of its own and
/// installs nothing that a list needs, so that the list it reads and the list the shards ran from
/// can never differ unseen.
#[test]
fn the_whole_list_of_a_system_is_made_by_its_first_shard_and_read_by_the_check() {
    const FILE: &str = "companion-e2e-whole.json";
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let shards = job(&workflow, "companion-e2e");
    let check = job(&workflow, "companion-e2e-check");
    let making = steps_called(&shards, "Make the whole list of the browser tests");
    assert_eq!(
        making.len(),
        1,
        "the shard job has not one step that makes the whole list"
    );
    let making = &making[0];
    assert!(
        !is_disabled(making),
        "the step that makes the whole list is disabled or lets its failure pass"
    );
    assert_eq!(
        step_condition(making),
        Some(compact("${{ matrix.shard == 1 }}")),
        "the whole list is not made by shard 1 alone"
    );
    assert_eq!(
        value_at(making, 8, "shell"),
        None,
        "the step that makes the whole list names a shell, which can drop its failure"
    );
    let export = format!("export PLAYWRIGHT_JSON_OUTPUT_FILE=\"$kr_artifacts/{FILE}\"");
    let command: Vec<String> = [
        ". scripts/lib/artifacts-dir.sh",
        "kr_artifacts_dir",
        export.as_str(),
        "pnpm -C apps/companion exec playwright test --list --reporter=json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        run_lines(making),
        command,
        "the step that makes the whole list does not write Playwright's list, with no shard, to the file {FILE} in the evidence directory"
    );
    for port in ["KR_E2E_HARNESS_PORT", "KR_E2E_DESKTOP_PORT"] {
        assert!(
            value_at(making, 10, port).is_some(),
            "the step that makes the whole list sets no {port}, which the configuration reads"
        );
    }
    let made = position_called(&shards, "Make the whole list of the browser tests")
        .expect("the step that makes the whole list stands in the shard job");
    let driven = position_of_tool(&shards, "pnpm -C apps/companion run e2e")
        .expect("the shard job runs the browser tests");
    assert!(
        made < driven,
        "the whole list is not made before the browser run"
    );
    // The file that the check reads is the one that the shard writes.
    let script = fs::read_to_string(repository().join("scripts/check-e2e-shards.py"))
        .expect("the shard check");
    assert!(
        script
            .lines()
            .any(|line| line == format!("WHOLE = \"{FILE}\"")),
        "the check of the shards does not read the file {FILE} that shard 1 writes"
    );
    // The check job reads the list from the evidence and makes none.
    for word in ["playwright", "--list", "--whole", "pnpm"] {
        assert!(
            !check.contains(word),
            "the check of the shards makes or takes a whole list of its own: it names {word}"
        );
    }
}

/// The inputs of a step: its `with:` block, without the blank line that ends the step.
fn inputs_of(step: &str) -> Option<&str> {
    step.split_once("\n        with:\n")
        .map(|(_, inputs)| inputs.trim_end())
}

/// The keys that stand at `indent` in a step, in the order they are written.
fn keys_at(step: &str, indent: usize) -> Vec<String> {
    step.lines()
        .filter_map(key_value)
        .filter(|(at, ..)| *at == indent)
        .map(|(_, key, _)| key)
        .collect()
}

/// The condition each evidence upload's first try runs under, by workflow, job and the first
/// try's id. `None` is a first try with no condition of its own, which runs whenever its job does.
/// A first try that is never true would skip both tries and leave a job's evidence unkept without
/// any step failing, so the value of each one is held here, not only that it has one.
const FIRST_TRIES: &[(&str, &str, &str, Option<&str>)] = &[
    (
        "core-ci.yml",
        "rust",
        "keep-the-deployment-legs-logs",
        Some(
            "${{ always() && ((github.event_name == 'push' && github.ref == 'refs/heads/main') || (github.event_name == 'workflow_dispatch' && inputs.deployment_legs)) }}",
        ),
    ),
    (
        "core-ci.yml",
        "rust",
        "keep-the-performance-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "rust-tests",
        "keep-the-test-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "real-proxy",
        "keep-the-real-proxy-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "windows",
        "keep-the-test-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "shell-packages",
        "publish-the-patch-sets-and-identity-records",
        None,
    ),
    (
        "core-ci.yml",
        "android-app",
        "keep-the-android-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "ios",
        "keep-the-ios-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "companion",
        "keep-the-desktop-controls-evidence",
        Some("${{ !cancelled() && runner.os == 'macOS' }}"),
    ),
    (
        "core-ci.yml",
        "companion",
        "keep-the-native-backend-evidence",
        Some("${{ !cancelled() && runner.os == 'Linux' }}"),
    ),
    (
        "core-ci.yml",
        "companion-e2e",
        "keep-the-end-to-end-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "macos",
        "keep-the-test-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "core-ci.yml",
        "macos-reference",
        "keep-the-test-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "conformance.yml",
        "linux",
        "keep-the-result-and-the-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "conformance.yml",
        "macos",
        "keep-the-result-and-the-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "conformance.yml",
        "windows",
        "keep-the-result-and-the-evidence",
        Some("${{ !cancelled() }}"),
    ),
    (
        "conformance.yml",
        "linux",
        "keep-the-conformance-summary",
        Some("${{ !cancelled() && steps.conformance-summary.outputs.written == 'true' }}"),
    ),
    (
        "conformance.yml",
        "macos",
        "keep-the-conformance-summary",
        Some("${{ !cancelled() && steps.conformance-summary.outputs.written == 'true' }}"),
    ),
    (
        "conformance.yml",
        "windows",
        "keep-the-conformance-summary",
        Some("${{ !cancelled() && steps.conformance-summary.outputs.written == 'true' }}"),
    ),
    ("keep-evidence-test.yml", "first-try", "first", None),
    ("keep-evidence-test.yml", "second-try", "first", None),
    ("keep-evidence-test.yml", "both-fail", "first", None),
];

/// The commands of a step's `run: |` block: the lines under the key, as they are written without
/// the indentation of the block, up to the next key or the end of the step. A line before the
/// commands, between them or after them is one of them.
fn commands_of(step: &str) -> Option<Vec<&str>> {
    let (_, block) = step.split_once("\n        run: |\n")?;
    let mut lines: Vec<&str> = block
        .lines()
        .take_while(|line| line.trim().is_empty() || line.starts_with("          "))
        .collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    Some(
        lines
            .into_iter()
            .map(|line| line.strip_prefix("          ").unwrap_or(line))
            .collect(),
    )
}

/// The macOS job's matrix is exactly four entries, each once: the three legs that divide the
/// workspace's tests and the demonstrations. A count of at least three lets a matrix without the
/// demonstrations pass, and one with a leg more runs a leg that the division does not account for.
#[test]
fn the_macos_job_runs_exactly_the_four_legs_it_is_meant_to_have() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    assert_eq!(
        sorted_macos_parts(&job(&workflow, "macos")),
        MACOS_PARTS,
        "the macOS job's matrix is not the four entries it is meant to have, each once"
    );
}

/// Each test leg's own program build comes before the Test step. The step is the leg's own, found
/// by its condition: the first step that runs the shared build command is the first leg's, and
/// says nothing of where another leg's build stands.
#[test]
fn each_macos_test_legs_own_program_build_comes_before_its_test_step() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let macos = job(&workflow, "macos");
    let test = position_of_tool(&macos, TEST_TOOL).expect("the macOS job has a Test step");
    for leg in ["tests-1", "tests-2", "tests-3"] {
        let build = program_build_of(&macos, leg);
        assert!(
            position_of_step(&macos, &build).is_some_and(|built| built < test),
            "the {leg} leg's program build comes after the Test step"
        );
    }
}

/// The registry holds the crates of every target before the Test step on each leg whose suites
/// resolve a package offline for a target this runner does not build: `kr-cli`'s retained-surface
/// reading (`tests-2`) and the release crate's check of the companion bundle workflow (`tests-3`),
/// which asks `cargo tree --offline` for the Windows target. A macOS build downloads no crate of
/// that target, and a run that starts with no cache entry has none in the registry.
#[test]
fn each_macos_test_leg_that_resolves_a_package_offline_fetches_every_targets_crates_first() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let macos = job(&workflow, "macos");
    let steps = steps_of(&macos);
    let test = position_of_tool(&macos, TEST_TOOL).expect("the macOS job has a Test step");
    for leg in ["tests-2", "tests-3"] {
        assert!(
            steps.iter().take(test).any(|step| {
                step.lines()
                    .any(|line| starts(line, "cargo fetch --locked"))
                    && !is_disabled(step)
                    && runs_on_leg(step, leg)
            }),
            "no step before the Test step fetches the crates of every target on the {leg} leg"
        );
    }
}

// The Linux division. The workspace's tests run in three jobs, so that no one step runs into its
// limit: the `rust` job, which runs the packages that no other job lists and every step after the
// tests that is not named for another job, and the two legs of the `rust-tests` job, `tests-2` (the
// controller) and `tests-3` (the command line and the worker). Each leg's packages are its matrix
// entry's, and `scripts/check-linux-test-division.py` holds the three lists to the workspace's
// members.

/// The `part` of each leg of the `rust-tests` job, and the name of each leg's job.
const LINUX_PARTS: [&str; 2] = ["tests-2", "tests-3"];
const LINUX_LEG_NAMES: [&str; 2] = ["rust-tests-2", "rust-tests-3"];

/// The command that starts the tests of a leg of the `rust-tests` job, which both legs' Test steps
/// share: the packages are the matrix entry's.
const LINUX_TEST_TOOL: &str = "cargo test --locked ${{ matrix.packages }}";

/// The first words of the `rust` job's Test step, whose packages follow as `-p` words.
const RUST_TEST_TOOL: &str = "cargo test --locked -p companion-platform ";

/// The command that builds the programs a Linux job's suites start.
const LINUX_PROGRAM_BUILD: &str = "cargo build --locked --workspace --examples";

/// The programs each Linux job builds before its Test step: the ones its suites find beside their
/// test program and that no package of its own list builds. The `rust` job's suites start the
/// command line, its restoration guard, the controller and the worker; the controller's start the
/// worker, the plugin host, the forwarder, the Codex stand-in and the description process; the
/// command line's and the worker's start the controller with its held build and its stub
/// inference process, the forwarder, the stand-in service manager, the plugin host, the
/// description process and the Codex stand-in.
const LINUX_PROGRAMS: [(&str, Option<&str>, &[&str]); 3] = [
    (
        "rust",
        None,
        &["kr", "kr-attach-guard", "kr-controller", "kr-worker"],
    ),
    (
        "rust-tests",
        Some("tests-2"),
        &[
            "kr-worker",
            "kr-plugin-host",
            "kr-hook",
            "codex-stand-in",
            "kr-describe-inference",
        ],
    ),
    (
        "rust-tests",
        Some("tests-3"),
        &[
            "kr-controller",
            "kr-controller-held",
            "kr-stub-inference",
            "kr-hook",
            "kr-manager-stand-in",
            "kr-plugin-host",
            "kr-describe-inference",
            "codex-stand-in",
        ],
    ),
];

/// The steps of a job that have exactly this name.
fn steps_called(job: &str, name: &str) -> Vec<String> {
    let first = format!("      - name: {name}");
    steps_of(job)
        .into_iter()
        .filter(|step| {
            step.lines()
                .next()
                .is_some_and(|line| without_comment(line) == first)
        })
        .collect()
}

/// Where in the job's steps the first step with this exact name stands.
fn position_called(job: &str, name: &str) -> Option<usize> {
    let first = format!("      - name: {name}");
    steps_of(job).iter().position(|step| {
        step.lines()
            .next()
            .is_some_and(|line| without_comment(line) == first)
    })
}

/// The words of a step's `run:` text, from the key's own line to the next key of the step.
fn run_words(step: &str) -> Vec<String> {
    let lines: Vec<&str> = step.lines().collect();
    let Some(at) = lines.iter().position(|line| {
        key_value(line).is_some_and(|(indent, key, _)| indent == 8 && key == "run")
    }) else {
        return Vec::new();
    };
    let mut words: Vec<String> = Vec::new();
    let on_the_key = key_value(lines[at]).map_or("", |(.., value)| value);
    words.extend(
        on_the_key
            .split_whitespace()
            .filter(|word| *word != ">-" && *word != "|")
            .map(str::to_owned),
    );
    for line in &lines[at + 1..] {
        let indent = line.len() - line.trim_start().len();
        if !line.trim().is_empty() && indent <= 8 {
            break;
        }
        words.extend(line.split_whitespace().map(str::to_owned));
    }
    words
}

/// The packages a list of command words names, each after a `-p`.
fn packages_after_p(words: &[String]) -> Vec<String> {
    words
        .windows(2)
        .filter(|pair| pair[0] == "-p")
        .map(|pair| pair[1].clone())
        .collect()
}

/// The packages the `rust` job's Test step runs, as the `-p` words of its command.
fn rust_packages(workflow: &str) -> Vec<String> {
    let tests = steps_called(&job(workflow, "rust"), "Test");
    assert_eq!(tests.len(), 1, "the rust job has not one step called Test");
    packages_after_p(&run_words(&tests[0]))
}

/// Each entry of a job's matrix as its own text, from the `- name:` line to the line after it that
/// stands further left than the entry's keys, the entries that name a `part`.
fn matrix_entries(job: &str) -> Vec<String> {
    let lines: Vec<&str> = job.lines().collect();
    (0..lines.len())
        .filter(|&index| {
            lines[index].starts_with("          - name:")
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.trim_start().starts_with("part:"))
        })
        .map(|start| {
            let end = lines[start + 1..]
                .iter()
                .position(|line| {
                    !line.trim().is_empty() && line.len() - line.trim_start().len() < 12
                })
                .map_or(lines.len(), |offset| start + 1 + offset);
            lines[start..end].join("\n")
        })
        .collect()
}

/// The steps of the `rust-tests` job that run on the leg `part`, in the order they run.
fn steps_on_leg(job: &str, part: &str) -> Vec<String> {
    steps_of(job)
        .into_iter()
        .filter(|step| runs_on_leg(step, part))
        .collect()
}

/// The landing workflow's text.
fn landing_workflow() -> String {
    fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow")
}

/// The workspace's tests run in the `rust` job and in the two legs of the `rust-tests` job, each on
/// a hosted Linux runner, none of them disabled, conditional or waiting for another job, so that
/// no job can be left out of a run, and a failure in one leg does not end the other.
#[test]
fn the_linux_tests_run_in_the_rust_job_and_in_two_legs_of_the_rust_tests_job() {
    let workflow = landing_workflow();
    let names = jobs_of(&workflow);
    for name in ["rust", "rust-tests"] {
        assert!(
            names.iter().any(|read| read == name),
            "the landing workflow has no {name} job"
        );
        let text = job(&workflow, name);
        let head = header(&text);
        assert!(
            !is_disabled(&head),
            "the {name} job is disabled or lets its failure pass"
        );
        assert_eq!(
            value_at(&head, 4, "runs-on").as_deref(),
            Some("ubuntu-24.04"),
            "the {name} job runs on a runner other than ubuntu-24.04"
        );
        assert_eq!(
            job_condition(&text),
            None,
            "the {name} job runs under a condition"
        );
        assert!(
            head.lines()
                .all(|line| key_value(line)
                    .is_none_or(|(indent, key, _)| indent != 4 || key != "needs")),
            "the {name} job waits for another, which can leave it skipped"
        );
        assert!(
            text.lines()
                .all(|line| key_value(line).is_none_or(|(_, key, _)| key != "exclude")),
            "the {name} job's matrix leaves a leg out"
        );
    }
    assert_eq!(
        value_at(&job(&workflow, "rust"), 4, "name").as_deref(),
        Some("rust"),
        "the rust job is not named rust"
    );
    let text = job(&workflow, "rust-tests");
    assert_eq!(
        value_at(&text, 4, "name").as_deref(),
        Some("${{ matrix.name }}"),
        "the rust-tests job is not named for its leg"
    );
    assert_eq!(
        value_at(&text, 6, "fail-fast").as_deref(),
        Some("false"),
        "a failed leg of the rust-tests job ends the other"
    );
    let mut parts = legs(&text);
    parts.sort();
    assert_eq!(
        parts, LINUX_PARTS,
        "the rust-tests job's matrix is not the two legs it is meant to have, each once"
    );
    let named: Vec<Option<String>> = matrix_entries(&text)
        .iter()
        .map(|entry| value_at(entry, 12, "name"))
        .collect();
    assert_eq!(
        named,
        LINUX_LEG_NAMES.map(|name| Some(name.to_owned())),
        "the rust-tests job's legs are not named rust-tests-2 and rust-tests-3"
    );
}

/// Whether the keys at `indent` in `text` have a `defaults` block that names a `shell`, on the key's
/// own line or on any line of its block, with the comments left out. It reads the word as plain text
/// in a line, so a plain or a quoted key, a flow mapping on one line (also on the line after `run:`)
/// and a value all count. It does not read a key that an escape spells (`"sh\x65ll"`), an alias for a
/// block, a `shell` after a quoted ` #` on its line (the cut at ` #` ignores quotes), or a flow
/// mapping that goes on at or left of its key's column. A default shell changes how every step below it runs its commands, and
/// `bash {0}` leaves out the `-e` that fails a step when a command in it fails.
fn defaults_set_a_shell(text: &str, indent: usize) -> bool {
    let mut inside = false;
    for line in text.lines() {
        let code = line.split(" #").next().unwrap_or_default();
        if code.trim().is_empty() || code.trim_start().starts_with('#') {
            continue;
        }
        let at = code.len() - code.trim_start().len();
        if let Some((found, name, value)) = key_value(code)
            && found == indent
            && name == "defaults"
        {
            if value.contains("shell") {
                return true;
            }
            inside = true;
            continue;
        }
        if inside && at <= indent {
            inside = false;
        }
        if inside && code.contains("shell") {
            return true;
        }
    }
    false
}

/// The division's check runs, put through its own cases first and then against the workspace, and
/// then the comparison of the features each job builds with and of the test targets that need a
/// feature, in a step that is not disabled and that stands before the Test step of each of the three
/// jobs, so that removing a leg, or a check, cannot leave packages that run in no job, a feature a
/// job lacks or a test target that Cargo skips there and still pass. Each command stands on a line
/// of its own, with nothing after it that could swallow its failure, and the step names no shell and
/// sets no shell option, and neither the workflow nor either job sets a default shell.
#[test]
fn each_linux_test_job_checks_the_division_before_its_test_step() {
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    assert!(
        !defaults_set_a_shell(&workflow, 0),
        "the workflow sets a default shell, which can drop the failure of a step that runs the division's check"
    );
    for name in ["rust", "rust-tests"] {
        let text = job(&workflow, name);
        assert!(
            !defaults_set_a_shell(&text, 4),
            "the {name} job sets a default shell, which can drop the failure of a step that runs the division's check"
        );
        let test = position_called(&text, "Test")
            .unwrap_or_else(|| panic!("the {name} job has no step called Test"));
        for tool in [
            "python3 scripts/check-linux-test-division.py self-test",
            "python3 scripts/check-linux-test-division.py check --locked",
            "python3 scripts/check-linux-test-division.py features",
            "python3 scripts/check-linux-test-division.py targets",
        ] {
            let held: Vec<String> = steps_of(&text)
                .into_iter()
                .filter(|step| step.lines().any(|line| starts(line, tool)))
                .collect();
            assert_eq!(held.len(), 1, "one step of the {name} job runs {tool}");
            assert!(
                held[0].lines().any(|line| line.trim() == tool),
                "the {name} job's step runs {tool} with more on its line than the command"
            );
            assert!(
                !is_disabled(&held[0]),
                "the {name} job's step that runs {tool} is disabled"
            );
            assert_eq!(
                value_at(&held[0], 8, "shell"),
                None,
                "the {name} job's step that runs {tool} names a shell, which can drop its failure"
            );
            assert!(
                !held[0].lines().any(|line| line.trim().starts_with("set ")),
                "the {name} job's step that runs {tool} sets a shell option, which can drop its failure"
            );
            assert_eq!(
                step_condition(&held[0]),
                None,
                "the {name} job's step that runs {tool} runs under a condition the job does not"
            );
            assert!(
                position_of_tool(&text, tool).is_some_and(|check| check < test),
                "the {name} job's step that runs {tool} comes after its Test step"
            );
        }
    }
}

/// The `rust-tests` job has exactly one Test step for each leg, and each of them runs on its leg
/// alone (its `if` is `matrix.part == '<leg>'` and nothing else), is not disabled and lets no
/// failure pass (`if: false` and a `continue-on-error` other than `false` are refused), names no
/// shell (a `shell` key would change what its command does), and its command is exactly
/// `cargo test --locked ${{ matrix.packages }}`: the leg's matrix entry is the division, and a flag
/// after the packages (`--lib`, `--no-run`, a test name) would run fewer tests of the packages the
/// division gives it without any list, cargo form or class of the other cases changing.
#[test]
fn each_leg_of_the_rust_tests_job_runs_exactly_the_command_that_selects_its_packages() {
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let text = job(&workflow, "rust-tests");
    let expected: Vec<String> = LINUX_TEST_TOOL
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let tests = steps_called(&text, "Test");
    assert_eq!(
        tests.len(),
        LINUX_PARTS.len(),
        "the rust-tests job has not one Test step for each of its legs"
    );
    for part in LINUX_PARTS {
        let own = compact(&format!("${{{{ matrix.part == '{part}' }}}}"));
        let held: Vec<&String> = tests
            .iter()
            .filter(|step| step_condition(step) == Some(own.clone()))
            .collect();
        assert_eq!(
            held.len(),
            1,
            "the {part} leg has not one Test step whose condition is only {own}"
        );
        assert!(
            !is_disabled(held[0]),
            "the {part} leg's Test step is disabled or lets its failure pass"
        );
        assert_eq!(
            value_at(held[0], 8, "shell"),
            None,
            "the {part} leg's Test step names a shell, which can change what its command does"
        );
        assert_eq!(
            run_words(held[0]),
            expected,
            "the {part} leg's Test step does not run exactly {LINUX_TEST_TOOL}"
        );
    }
}

/// Each job's Test step has a limit of its own, which is its estimate and half as much again,
/// rounded up to 5 minutes: the build counted at the longest build seen, 28.4 minutes, and each
/// package's programs at the slower measurement, so that on a runner as slow as that the estimate
/// is two thirds of the limit. The `rust` job's step takes 140, and the two legs' take their
/// entry's `minutes`, 140 and 155.
#[test]
fn each_linux_test_steps_limit_is_its_estimate_and_half_as_much_again() {
    const ESTIMATES: [(&str, f64, u32); 3] = [
        ("rust", 91.5, 140),
        ("tests-2", 92.2, 140),
        ("tests-3", 102.2, 155),
    ];
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    for (_, estimate, limit) in ESTIMATES {
        assert_eq!(
            limit,
            (estimate * 1.5 / 5.0).ceil() as u32 * 5,
            "{limit} is not the estimate {estimate} and half as much again, rounded up to 5"
        );
    }
    let rust = steps_called(&job(&workflow, "rust"), "Test");
    assert_eq!(rust.len(), 1, "the rust job has not one step called Test");
    assert_eq!(
        step_limit(&rust[0], None),
        Some(ESTIMATES[0].2),
        "the rust job's Test step has a limit other than {}",
        ESTIMATES[0].2
    );
    let text = job(&workflow, "rust-tests");
    let matrix = matrix_legs(&text);
    for (part, _, limit) in &ESTIMATES[1..] {
        let leg = matrix
            .iter()
            .find(|leg| leg.part == *part)
            .unwrap_or_else(|| panic!("the rust-tests job has no {part} leg"));
        assert_eq!(
            leg.minutes,
            Some(*limit),
            "the {part} leg has minutes other than {limit}"
        );
        let tests: Vec<String> = steps_called(&text, "Test")
            .into_iter()
            .filter(|step| runs_on_leg(step, part))
            .collect();
        assert_eq!(
            tests.len(),
            1,
            "the {part} leg has not one step called Test"
        );
        assert_eq!(
            value_at(&tests[0], 8, "timeout-minutes").map(|value| compact(&value)),
            Some("${{matrix.minutes}}".to_owned()),
            "the {part} leg's Test step does not take its limit from the entry's minutes"
        );
    }
    // The matrix job has a limit of its own that the legs' steps fit in (the case that reads every
    // job's limits holds the sums); it is under the 360 minutes at which GitHub ends a hosted job.
    let limit = value_at(&header(&text), 4, "timeout-minutes")
        .and_then(|value| value.parse::<u32>().ok())
        .expect("the rust-tests job has a limit of its own");
    assert!(
        limit < HOSTED_JOB_MINUTES,
        "the rust-tests job's limit of {limit} is not under the {HOSTED_JOB_MINUTES} GitHub ends a hosted job at"
    );
}

/// Each step that tests or builds a package stands in the job whose list holds that package: the
/// boundary, the mount checks, the credential store, the two release perf steps and the deployment
/// legs with the pairing leg in the `rust` job, whose list holds the packages they test, the
/// controller's teardown step in the leg that has `kr-controller`, and the command line's stub-daemon
/// step in the leg that has `kr-cli`. The pairing leg's script builds three programs that no
/// package of the `rust` job's list holds, in a step of its own that stands before the leg, under
/// the leg's condition and with a limit of its own, and the leg keeps its own limit of 30.
#[test]
fn each_step_after_the_linux_tests_stands_in_the_job_whose_packages_it_tests() {
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let rust = job(&workflow, "rust");
    let listed = rust_packages(&workflow);
    let tests = job(&workflow, "rust-tests");
    let matrix = matrix_legs(&tests);
    for (step, packages) in [
        ("Repository boundary", &["kr-project"][..]),
        (
            "Mount checks inside a mount namespace of this account's own",
            &["kr-changeset", "kr-project", "kr-transfer"][..],
        ),
        (
            "A collection key is kept in this runner's credential store",
            &["kr-client"][..],
        ),
        ("Terminal output handling", &["kr-term"][..]),
        ("Transport scheduling and reconnect", &["kr-transport"][..]),
        (
            "The deployment answers every leg",
            &["kr-sync-integration", "kr-e2e-m1b"][..],
        ),
        ("The checkpoint's pairing leg", &["kr-e2e-m1b"][..]),
    ] {
        assert_eq!(
            steps_called(&rust, step).len(),
            1,
            "the rust job has not one step called {step}"
        );
        assert!(
            steps_called(&tests, step).is_empty(),
            "the rust-tests job has a step called {step}, which tests packages of the rust job"
        );
        for package in packages {
            assert!(
                listed.iter().any(|listed| listed == package),
                "the step {step} tests {package}, which the rust job's Test step does not run"
            );
            assert!(
                matrix
                    .iter()
                    .all(|leg| !leg.packages.iter().any(|word| word == package)),
                "a leg of the rust-tests job runs {package}, which the step {step} of the rust job tests"
            );
        }
    }
    for (step, part, package) in [
        (
            "A test tree made without a service manager calls none",
            "tests-2",
            "kr-controller",
        ),
        (
            "A standalone start says why a stub daemon ended",
            "tests-3",
            "kr-cli",
        ),
    ] {
        let named = steps_called(&tests, step);
        assert_eq!(
            named.len(),
            1,
            "the rust-tests job has not one step called {step}"
        );
        assert!(
            steps_called(&rust, step).is_empty(),
            "the rust job still has the step {step}"
        );
        assert!(
            !is_disabled(&named[0]),
            "the step {step} is disabled or lets its failure pass"
        );
        for leg in &matrix {
            let holds = leg.packages.iter().any(|word| word == package);
            assert_eq!(
                holds,
                leg.part == part,
                "the {} leg's packages do not fit the step {step}, which tests {package}",
                leg.part
            );
            assert_eq!(
                runs_on_leg(&named[0], &leg.part),
                holds,
                "the step {step} does not run on the leg that has {package}, and on no other"
            );
        }
    }
    let pairing = steps_called(&rust, "The checkpoint's pairing leg");
    let build = steps_called(&rust, "Build the programs the pairing leg starts");
    assert_eq!(
        build.len(),
        1,
        "the rust job has not one step that builds the programs the pairing leg starts"
    );
    assert!(
        !is_disabled(&build[0]),
        "the step that builds the pairing leg's programs is disabled"
    );
    assert_eq!(
        step_condition(&build[0]),
        step_condition(&pairing[0]),
        "the step that builds the pairing leg's programs runs under another condition than the leg"
    );
    assert_eq!(
        value_at(&build[0], 8, "timeout-minutes").as_deref(),
        Some("20"),
        "the step that builds the pairing leg's programs has a limit other than 20"
    );
    assert_eq!(
        value_at(&pairing[0], 8, "timeout-minutes").as_deref(),
        Some("30"),
        "the pairing leg has a limit other than 30"
    );
    let command = "cargo build --locked --quiet -p kr-cli -p kr-controller -p kr-worker --bins";
    assert_eq!(
        run_words(&build[0]).join(" "),
        command,
        "the step that builds the pairing leg's programs does not run the script's own build"
    );
    let script = fs::read_to_string(repository().join("scripts/e2e-m1b.sh"))
        .expect("the pairing leg's script");
    assert!(
        script.contains(command),
        "the pairing leg's script does not build its programs by `{command}`"
    );
    let at = |name| position_called(&rust, name).unwrap_or_else(|| panic!("no step called {name}"));
    assert!(
        at("The deployment answers every leg") < at("Build the programs the pairing leg starts")
            && at("Build the programs the pairing leg starts") < at("The checkpoint's pairing leg"),
        "the step that builds the pairing leg's programs does not stand between the deployment legs and the pairing leg"
    );
}

/// The `rust` job keeps the steps its callers read, in this order: the one that runs the packages
/// of its list, the deployment legs and the pairing leg. Its Test step runs a plain list of
/// packages, as `-p` words, and no flag but `--locked`: no `--workspace`, no `--exclude`, and no
/// `--no-fail-fast`.
#[test]
fn the_rust_job_keeps_the_steps_the_deploy_window_reads_and_tests_a_list_of_packages() {
    let workflow = landing_workflow();
    let text = job(&workflow, "rust");
    let mut at = Vec::new();
    for name in [
        "Test",
        "The deployment answers every leg",
        "The checkpoint's pairing leg",
    ] {
        assert_eq!(
            steps_called(&text, name).len(),
            1,
            "the rust job has not one step called {name}"
        );
        at.push(position_called(&text, name).expect("a step"));
    }
    assert!(
        at.windows(2).all(|pair| pair[0] < pair[1]),
        "the rust job's Test step, deployment legs and pairing leg are not in this order"
    );
    let test = &steps_called(&text, "Test")[0];
    let words = run_words(test);
    assert!(
        words.join(" ").starts_with(RUST_TEST_TOOL),
        "the rust job's Test step does not start with {RUST_TEST_TOOL}"
    );
    assert!(
        words[..3] == ["cargo", "test", "--locked"]
            && words[3..]
                .iter()
                .enumerate()
                .all(|(index, word)| if index % 2 == 0 {
                    word == "-p"
                } else {
                    !word.starts_with('-')
                }),
        "the rust job's Test step is not a plain list of -p words: {}",
        words.join(" ")
    );
    assert!(
        !is_disabled(test),
        "the rust job's Test step is disabled or lets its failure pass"
    );
}

/// The `rust` job's step that checks the tester bundle reads the plugins repository only after it has
/// refused three things about the lock, each with a sentence of its own and an end of the step: a
/// commit that is not 40 lower-case hexadecimal digits, a repository that is not the one the step
/// fetches, and a tree address that is not the text the bundle script writes for it. It fetches the
/// repository's main line whole, by its full ref name, since a tag of the short name would be taken
/// before the branch. It never fetches the commit by its own identifier, because a hosting service can
/// serve through a repository's address a commit that only a fork of it holds. It then refuses a
/// commit that the fetched main line does not hold and a commit that is not an ancestor of its head,
/// checks the commit out, and refuses a checkout whose commit is not the lock's. The check of the
/// committed generated files that names no list of roots comes first, and the check with the list
/// comes last. Each line held here is held whole, so that a condition turned round, a line dropped
/// or written twice, and a line moved all fail the case. The address of the repository and the two
/// reads of the lock are held too, so that a change of the address to another repository fails it.
#[test]
fn the_rust_jobs_tester_step_refuses_a_lock_that_does_not_name_what_it_fetches() {
    let workflow = landing_workflow();
    let text = job(&workflow, "rust");
    let name = "The tester bundle matches its lock and the list of tester roots";
    let steps = steps_called(&text, name);
    assert_eq!(
        steps.len(),
        1,
        "the rust job has not one step called {name}"
    );
    let lines = run_lines(&steps[0]);
    assert_eq!(
        lines.first().map(String::as_str),
        Some("set -euo pipefail"),
        "the step does not start with set -euo pipefail"
    );
    assert_eq!(
        lines.iter().filter(|line| line.contains(" fetch ")).count(),
        1,
        "the step does not fetch exactly once"
    );

    // Each line of the step that this case holds, in the order the step runs them, and whether a
    // refusal follows it: the sentence on the error output, then `exit 1`, then `fi`.
    let held: [(&str, &str, bool); 16] = [
        (
            "the check with no list of roots",
            "bash scripts/sync-bundled-plugins.sh --verify --flavour tester",
            false,
        ),
        (
            "the address of the repository the step fetches",
            r#"repository="https://github.com/kalapowered/kalareach-plugins""#,
            false,
        ),
        (
            "the read of the lock's commit",
            r#"commit="$(lock_source commit)""#,
            false,
        ),
        (
            "the refusal of a commit that is not 40 lower-case hexadecimal digits",
            r#"if [[ ! "$commit" =~ ^[0-9a-f]{40}$ ]]; then"#,
            true,
        ),
        (
            "the read of the lock's repository",
            r#"locked_repository="$(lock_source repository)""#,
            false,
        ),
        (
            "the refusal of another repository",
            r#"if [ "$locked_repository" != "$repository" ]; then"#,
            true,
        ),
        (
            "the read of the lock's tree address",
            r#"tree_url="$(lock_source tree_url)""#,
            false,
        ),
        (
            "the read of the lock's generation path",
            r#"generation_path="$(lock_source generation_path)""#,
            false,
        ),
        (
            "the refusal of a tree address that is not the one the bundle script writes",
            r#"if [ "$tree_url" != "$repository/tree/$commit/$generation_path" ]; then"#,
            true,
        ),
        (
            "the fetch of the main line, whole, by its full ref name",
            r#"git -C "$plugins" fetch --quiet "$repository.git" refs/heads/main"#,
            false,
        ),
        (
            "the refusal of a commit that the fetched main line does not hold",
            r#"if ! git -C "$plugins" cat-file -e "$commit^{commit}" 2>/dev/null; then"#,
            true,
        ),
        (
            "the refusal of a commit that is not an ancestor of the main line's head",
            r#"if ! git -C "$plugins" merge-base --is-ancestor "$commit" FETCH_HEAD 2>/dev/null; then"#,
            true,
        ),
        (
            "the checkout of the lock's commit",
            r#"git -C "$plugins" checkout --quiet "$commit""#,
            false,
        ),
        (
            "the read of the checkout's head",
            r#"checked_out="$(git -C "$plugins" rev-parse HEAD)""#,
            false,
        ),
        (
            "the refusal of a checkout that is not at the lock's commit",
            r#"if [ "$checked_out" != "$commit" ]; then"#,
            true,
        ),
        (
            "the check with the list of roots",
            r#"bash scripts/sync-bundled-plugins.sh --verify --flavour tester --tester-roots "$plugins/tester-roots.txt""#,
            false,
        ),
    ];
    let mut stands = Vec::new();
    for (label, whole, refuses) in held {
        let mut found = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.as_str() == whole);
        let (first, second) = (found.next(), found.next());
        assert!(
            first.is_some() && second.is_none(),
            "the step does not hold exactly once, as the line {whole}, {label}"
        );
        let index = first.map_or(0, |(index, _)| index);
        if refuses {
            let sentence = lines
                .get(index + 1)
                .is_some_and(|line| line.starts_with("echo \"") && line.ends_with("\" >&2"));
            assert!(
                sentence
                    && lines.get(index + 2).map(String::as_str) == Some("exit 1")
                    && lines.get(index + 3).map(String::as_str) == Some("fi"),
                "{label} does not end the step with a sentence on the error output, `exit 1` and `fi`"
            );
        }
        stands.push((label, index));
    }
    assert!(
        stands.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "the step does not run the lines held here in their order: {}",
        stands
            .iter()
            .map(|(label, index)| format!("{label} at {index}"))
            .collect::<Vec<_>>()
            .join("; ")
    );
}

/// Each Linux job builds, before its Test step, each program that its suites start and that its own
/// Test step does not build, by the form that gives the programs the features of the whole
/// workspace (`--workspace --examples`, each program named by `--bin`, so that one a missing
/// feature leaves out fails the step), in a step with a limit of 20 minutes.
#[test]
fn each_linux_test_job_builds_the_programs_its_suites_start_before_its_test_step() {
    let workflow = landing_workflow();
    for (name, leg, programs) in LINUX_PROGRAMS {
        let text = job(&workflow, name);
        let here = match leg {
            Some(part) => format!("the {part} leg of the {name} job"),
            None => format!("the {name} job"),
        };
        let builds: Vec<String> = steps_of(&text)
            .into_iter()
            .filter(|step| step.lines().any(|line| starts(line, LINUX_PROGRAM_BUILD)))
            .filter(|step| leg.is_none_or(|part| runs_on_leg(step, part)))
            .collect();
        assert_eq!(
            builds.len(),
            1,
            "{here} has not one step that runs {LINUX_PROGRAM_BUILD}"
        );
        assert!(
            !is_disabled(&builds[0]),
            "{here}: the program build is disabled"
        );
        assert_eq!(
            value_at(&builds[0], 8, "timeout-minutes").as_deref(),
            Some("20"),
            "{here}: the program build has a limit other than 20"
        );
        let words = run_words(&builds[0]);
        assert_eq!(
            words[..5],
            ["cargo", "build", "--locked", "--workspace", "--examples"],
            "{here}: the program build is not made by the whole workspace's form"
        );
        let mut named: Vec<&str> = words[5..]
            .chunks(2)
            .map(|pair| {
                assert!(
                    pair[0] == "--bin" && pair.len() == 2,
                    "{here}: the program build has a word beyond its --bin flags: {pair:?}"
                );
                pair[1].as_str()
            })
            .collect();
        named.sort_unstable();
        let mut expected = programs.to_vec();
        expected.sort_unstable();
        assert_eq!(
            named, expected,
            "{here}: the program build does not name the programs the suites start, each by --bin"
        );
        let tests: Vec<usize> = (0..steps_of(&text).len())
            .filter(|&at| {
                let step = &steps_of(&text)[at];
                step.lines()
                    .next()
                    .is_some_and(|line| line == "      - name: Test")
                    && leg.is_none_or(|part| runs_on_leg(step, part))
            })
            .collect();
        assert_eq!(tests.len(), 1, "{here} has not one Test step");
        assert!(
            position_of_step(&text, &builds[0]).is_some_and(|built| built < tests[0]),
            "{here}: the program build comes after the Test step"
        );
    }
}

/// The `.rs` files under a folder, without descending into a build or a dependency folder.
fn rust_sources(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|name| name != "target" && name != "node_modules")
            {
                rust_sources(&path, found);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The package a source file belongs to: the `name` of the `[package]` of the nearest manifest above it.
fn package_of_source(path: &Path) -> Option<String> {
    path.ancestors().skip(1).find_map(|folder| {
        let manifest = fs::read_to_string(folder.join("Cargo.toml")).ok()?;
        manifest
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != "[package]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| {
                line.split_once('=')
                    .filter(|(key, _)| key.trim() == "name")
                    .map(|(_, value)| value.trim().trim_matches('"').to_owned())
            })
    })
}

/// Whether a text names the variable as a whole name, not as the start of a longer one.
fn names_variable(text: &str, variable: &str) -> bool {
    text.match_indices(variable).any(|(at, _)| {
        text[at + variable.len()..]
            .chars()
            .next()
            .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'))
    })
}

/// Every `KR_REQUIRE_*` name a text holds, whole.
fn required_names(text: &str) -> Vec<String> {
    const PREFIX: &str = "KR_REQUIRE_";
    text.match_indices(PREFIX)
        .map(|(at, _)| {
            text[at..]
                .chars()
                .take_while(|next| {
                    next.is_ascii_uppercase() || next.is_ascii_digit() || *next == '_'
                })
                .collect::<String>()
        })
        .filter(|name| name.len() > PREFIX.len())
        .collect()
}

/// The `KR_REQUIRE_*` names that the sources of the crates, the tests and the applications hold and
/// that no Linux job's Test step sets, each with the reason. The case below derives the others
/// from the packages that read them. A source that
/// names any other fails that case until the name stands here with its reason or a job sets it.
const NOT_SET_BY_A_LINUX_TEST_STEP: [(&str, &str); 12] = [
    (
        "KR_REQUIRE_AGENTS",
        "no step of the workflow and no script sets it",
    ),
    (
        "KR_REQUIRE_DEPLOYED_ORIGIN",
        "named by the end-to-end scripts, which the deployment legs of the rust job run after its Test step",
    ),
    (
        "KR_REQUIRE_DESCRIBE_WEIGHTS",
        "no step of the workflow and no script sets it",
    ),
    (
        "KR_REQUIRE_LINUX_TERMINALS",
        "no step of the workflow and no script sets it",
    ),
    (
        "KR_REQUIRE_M1B",
        "named by `scripts/e2e-m1b.sh`, which the pairing leg of the rust job runs after its Test step",
    ),
    (
        "KR_REQUIRE_NO_NETWORK",
        "no step of the workflow and no script sets it",
    ),
    (
        "KR_REQUIRE_PLUGIN_FIXTURES",
        "set by the workflow's own env for every job, not by a Test step",
    ),
    (
        "KR_REQUIRE_RELEASE_PROGRAM",
        "no step of the workflow and no script sets it",
    ),
    (
        "KR_REQUIRE_SHELL_PACKAGES",
        "named by `scripts/e2e-m1b.sh`, which the pairing leg of the rust job runs after its Test step",
    ),
    (
        "KR_REQUIRE_SYMBOLIC_LINKS",
        "set by a step of the windows job",
    ),
    (
        "KR_REQUIRE_UTF8_LOCALE",
        "set by steps of the shell-packages job and of the macOS shell jobs",
    ),
    (
        "KR_REQUIRE_VIRTUAL_DISPLAY",
        "set by the native backend step of the companion job",
    ),
];

/// The packages of a leg of the `rust-tests` job, from the `-p` words of its matrix entry.
fn leg_packages(job: &str, part: &str) -> Vec<String> {
    let leg = matrix_legs(job)
        .into_iter()
        .find(|leg| leg.part == part)
        .unwrap_or_else(|| panic!("the rust-tests job's matrix has no {part} leg"));
    packages_after_p(&leg.packages)
}

/// Each job sets up what its packages read and no more. For each required variable, every `.rs` file under `apps`,
/// `crates` and `tests` (the folders that hold the workspace's members, less this suite's own file)
/// that names it belongs to the package of the nearest manifest above it, that package is in one of
/// the three lists, and the Test step of that list's job sets the variable; no other job's Test step
/// sets it. Any other `KR_REQUIRE_*` name that those files hold must be on the list of names that no
/// Linux Test step sets, each with its reason, and nothing on that list is set by a Linux Test step
/// or held by no file. Programs: the count of steps of the `rust` job, the `tests-2` leg and the
/// `tests-3` leg whose text holds each needle below, which is the whole of what this reads of a
/// step's install (the cases for the cross compiler and the level step read their conditions). A
/// step installs a program for a job when a package of its list starts it: the
/// command line's login-item cases start the desktop file validator and read the entry with GLib's
/// own parser, so its leg takes the desktop packages whole, and the suite that resolves a Windows
/// build takes the cross compiler with it; the SSH server and tmux go with the command line and the
/// worker, and so does zsh, which the command line's terminal-profile cases read the profile command
/// with when the host has it; the controller's mount cases take the filesystem helper, as `kr-ipc`
/// and `kr-transfer` do in the `rust` job, which also keeps the desktop packages, for the
/// companion's backend, and zsh, for the agents' end-to-end crate.
#[test]
fn each_linux_test_job_sets_up_what_its_packages_read() {
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let rust = job(&workflow, "rust");
    let tests = job(&workflow, "rust-tests");
    let rust_test = &steps_called(&rust, "Test")[0];
    let leg_test = |part: &str| -> String {
        let held: Vec<String> = steps_called(&tests, "Test")
            .into_iter()
            .filter(|step| runs_on_leg(step, part))
            .collect();
        assert_eq!(held.len(), 1, "the {part} leg has not one Test step");
        held[0].clone()
    };
    // Each variable belongs to the job whose package reads it.
    let variables = [
        "KR_REQUIRE_PAIRED_SETUP",
        "KR_REQUIRE_SSHD",
        "KR_REQUIRE_FUSE",
        "KR_REQUIRE_SERVICE_MANAGER",
        "KR_REQUIRE_MULTIPLEXERS",
        "KR_REQUIRE_SEGMENTATION",
        "KR_REQUIRE_SECOND_GROUP",
        "KR_REQUIRE_CONTAINER_RUNTIME",
        "KR_REQUIRE_RELEASE_HISTORY",
        "KR_REQUIRE_MAPPED_USERS",
        "KR_REQUIRE_INITIAL_PID_NAMESPACE",
    ];
    let jobs = [
        ("the rust job", rust_packages(&workflow), rust_test.clone()),
        (
            "the tests-2 leg",
            leg_packages(&tests, "tests-2"),
            leg_test("tests-2"),
        ),
        (
            "the tests-3 leg",
            leg_packages(&tests, "tests-3"),
            leg_test("tests-3"),
        ),
    ];
    // This suite names each variable to check the workflow and reads none of them. The workspace's
    // members stand in these three folders (the companion's packages under `apps`).
    let mut sources = Vec::new();
    for folder in ["apps", "crates", "tests"] {
        rust_sources(&repository().join(folder), &mut sources);
    }
    sources.retain(|path| !path.ends_with("tests/conformance/tests/ci_evidence.rs"));
    // Every name the sources hold is in the list above, or on the list of names no Linux Test
    // step sets, and nothing on that list is set by a Linux Test step or is held by no source.
    let mut names: Vec<String> = sources
        .iter()
        .flat_map(|path| required_names(&fs::read_to_string(path).unwrap_or_default()))
        .collect();
    names.sort();
    names.dedup();
    for name in &names {
        assert!(
            variables.contains(&name.as_str())
                || NOT_SET_BY_A_LINUX_TEST_STEP
                    .iter()
                    .any(|(listed, _)| listed == name),
            "a source names {name}, which is not one of the variables whose job is derived and is on no list of names that no Linux Test step sets: say which job sets it, or why none does"
        );
    }
    for (listed, reason) in NOT_SET_BY_A_LINUX_TEST_STEP {
        assert!(
            names.iter().any(|name| name == listed),
            "{listed} is on the list of names that no Linux Test step sets and no source names it ({reason})"
        );
        for (label, _, step) in &jobs {
            assert!(
                !step
                    .lines()
                    .any(|line| line.trim() == format!("{listed}: \"1\"")),
                "{label}'s Test step sets {listed}, which the list says no Linux Test step sets ({reason})"
            );
        }
    }
    for variable in variables {
        let mut readers: Vec<String> = sources
            .iter()
            .filter(|path| {
                fs::read_to_string(path).is_ok_and(|text| names_variable(&text, variable))
            })
            .map(|path| {
                package_of_source(path)
                    .unwrap_or_else(|| panic!("{} belongs to no package", path.display()))
            })
            .collect();
        readers.sort();
        readers.dedup();
        assert!(
            !readers.is_empty(),
            "no source file of a crate or a test names {variable}: the search finds no reader"
        );
        for reader in &readers {
            assert!(
                jobs.iter()
                    .any(|(_, packages, _)| packages.contains(reader)),
                "{reader} reads {variable} and is in none of the three jobs' lists"
            );
        }
        for (label, packages, step) in &jobs {
            let reads: Vec<&String> = readers
                .iter()
                .filter(|reader| packages.contains(reader))
                .collect();
            let value = if variable == "KR_REQUIRE_PAIRED_SETUP" {
                r#""development""#
            } else {
                r#""1""#
            };
            assert_eq!(
                value_at(step, 10, variable).as_deref(),
                (!reads.is_empty()).then_some(value),
                "{label}'s Test step does not set exactly the variables its packages read: \
                 {variable} is read by {reads:?} of its packages"
            );
        }
    }
    // What each job installs, by a word of the step that does it: the number of steps in the rust
    // job, the tests-2 leg and the tests-3 leg that hold it.
    let steps_with = |text: &str, needle: &str, part: Option<&str>| -> usize {
        steps_of(text)
            .iter()
            .filter(|step| step.contains(needle) && part.is_none_or(|part| runs_on_leg(step, part)))
            .count()
    };
    for (needle, counts) in [
        ("libwebkit2gtk-4.1-dev", [1, 0, 1]),
        ("path: ~/.cache/kalareach/apt/desktop", [2, 0, 2]),
        ("apt-install.sh --deadline 300 openssh-server", [0, 0, 1]),
        ("apt-install.sh --deadline 300 tmux zsh", [0, 0, 1]),
        ("apt-install.sh --deadline 300 zsh", [1, 0, 0]),
        ("zsh --version", [1, 0, 1]),
        ("test -x /usr/bin/zsh", [1, 0, 1]),
        ("tmux -V", [0, 0, 1]),
        ("apt-install.sh --deadline 300 fuse3", [1, 1, 0]),
        ("gcc-mingw-w64-x86-64", [1, 0, 1]),
        ("path: ~/.cache/kalareach/apt/mingw", [2, 0, 2]),
        ("rustup target add wasm32-wasip2", [1, 1, 1]),
        (
            "rustup target add wasm32-wasip2 x86_64-pc-windows-gnu",
            [1, 0, 0],
        ),
        ("rustup target add x86_64-pc-windows-gnu", [0, 0, 1]),
        ("bash scripts/build-plugin-fixtures.sh", [1, 1, 1]),
        ("cargo fetch --locked", [1, 1, 1]),
    ] {
        assert_eq!(
            [
                steps_with(&rust, needle, None),
                steps_with(&tests, needle, Some("tests-2")),
                steps_with(&tests, needle, Some("tests-3")),
            ],
            counts,
            "the jobs that hold `{needle}` are not the rust job, the tests-2 leg and the tests-3 leg as {counts:?}"
        );
    }
}

#[test]
fn the_linux_controller_leg_requires_both_paired_setup_cases_with_tester_trust() {
    let workflow = landing_workflow();
    let tests = job(&workflow, "rust-tests");
    let name = "Paired setup with tester trust";
    let held = steps_called(&tests, name);
    assert_eq!(held.len(), 1);
    let step = &held[0];
    assert!(!is_disabled(step));
    assert_eq!(
        step_condition(step),
        Some(compact("${{ matrix.part == 'tests-2' }}"))
    );
    assert_eq!(value_at(step, 8, "shell"), None);
    assert_eq!(step_limit(step, None), Some(30));
    assert_eq!(
        value_at(step, 10, "KR_REQUIRE_PAIRED_SETUP").as_deref(),
        Some(r#""1""#)
    );
    assert!(
        !workflow.contains("KR_TEST_PRIVATE_PROGRAM_ROOT"),
        "hosted tests must check every program ancestor"
    );
    let steps = steps_on_leg(&tests, "tests-2");
    assert!(
        steps
            .iter()
            .position(|s| s.starts_with("      - name: Test\n"))
            .expect("controller Test")
            < steps.iter().position(|s| s == step).expect("tester step")
    );
    assert_eq!(
        run_lines(step),
        [
            "set -euo pipefail",
            "log=$(mktemp)",
            "cargo test --locked -p kr-controller --features testing,kr-plugin-catalogue/tester-trust --test network_catalogue -- \\",
            "--exact --color never --test-threads 1 \\",
            "paired_setup_spends_one_answer_and_keeps_one_applied_receipt \\",
            r#"setup_refuses_a_changed_program_expiry_and_revocation_at_commit | tee "$log""#,
            r#"grep -q '^test result: ok\. 2 passed; 0 failed; 0 ignored;' "$log""#,
        ]
    );
}

/// A level is one surface: the step of that name runs the cut's own check
/// (`scripts/check-retained-release.sh`) on a commit that moves the level, and the narrower-entries
/// check otherwise, and both run `kr-cli`'s retained_surface suite, which reads the tree for the
/// Windows target too. The cut's check refuses to start where a target it names is not installed.
/// Two jobs hold the step: the `rust` job of the landing workflow and the `release` job of the
/// package-release workflow. Each installs, in a step before it, every target the script names
/// (read from the script's own text): the step is not disabled, runs under no condition and has a
/// line that starts with `rustup target add` and names the target. The `rust` job also sets up the
/// cross compiler that the suite's Windows build needs, by the text of its steps before the level
/// step: its package, the archives' restore and save, and the two tools it checks (the case reads
/// that those steps are there; the other cases read how each is installed). The release job
/// installs the target alone: its check reads the release tree and builds nothing of the workspace
/// for Windows.
#[test]
fn the_job_that_runs_the_levels_check_installs_each_target_and_tool_it_needs_before_that_step() {
    let script = fs::read_to_string(repository().join("scripts/check-retained-release.sh"))
        .expect("the cut's check");
    let targets: Vec<String> = script
        .lines()
        .filter(|line| line.contains("grep -qx '") && line.contains("installed_targets"))
        .filter_map(|line| {
            let rest = line.split("grep -qx '").nth(1)?;
            Some(rest.split('\'').next()?.to_owned())
        })
        .collect();
    assert!(
        !targets.is_empty(),
        "the cut's check names no target that it needs installed"
    );
    for target in &targets {
        assert!(
            script.contains(&format!("rustup target add {target}")),
            "the cut's check does not say how to install {target}"
        );
    }
    let release = fs::read_to_string(repository().join(".github/workflows/package-release.yml"))
        .expect("the release workflow");
    // The workflow's file, its text, the job that must hold the step, and whether the job also
    // sets up the Windows cross compiler.
    for (file, workflow, required, cross_compiler) in [
        ("core-ci.yml", landing_workflow(), "rust", true),
        ("package-release.yml", release, "release", false),
    ] {
        let holders: Vec<String> = jobs_of(&workflow)
            .into_iter()
            .filter(|name| {
                position_called(&job(&workflow, name), "A level is one surface").is_some()
            })
            .collect();
        assert!(
            holders.iter().any(|name| name == required),
            "the {required} job of {file} does not hold the step `A level is one surface`"
        );
        for name in holders {
            let text = job(&workflow, &name);
            let at = position_called(&text, "A level is one surface").expect("the step");
            let before: Vec<String> = steps_of(&text).into_iter().take(at).collect();
            for target in &targets {
                let installed = before.iter().any(|step| {
                    !is_disabled(step)
                        && step_condition(step).is_none()
                        && step.lines().any(|line| {
                            starts(line, "rustup target add")
                                && line.split_whitespace().any(|word| word == target.as_str())
                        })
                });
                assert!(
                    installed,
                    "the {name} job of {file} has no step before `A level is one surface` that runs `rustup target add` for {target} and is neither disabled nor conditional"
                );
            }
            if !cross_compiler {
                continue;
            }
            for needle in [
                "gcc-mingw-w64-x86-64",
                "path: ~/.cache/kalareach/apt/mingw",
                "x86_64-w64-mingw32-gcc --version",
                "x86_64-w64-mingw32-windres --version",
            ] {
                assert!(
                    before.iter().any(|step| step.contains(needle)),
                    "the {name} job of {file} does not set up the Windows cross compiler (`{needle}`) before `A level is one surface`"
                );
            }
        }
    }
}

/// Each leg of the `rust-tests` job restores a cargo cache entry of its own and saves it on main,
/// starting from the `linux` entry until main has saved its own, fetches the crates of every target
/// before its Test step (`kr-cli`'s retained-surface reading resolves every target's packages
/// offline, and this job builds for Linux alone), and keeps its test evidence in an artifact named
/// for the leg, apart from the performance evidence and the deployment legs' logs.
#[test]
fn each_leg_of_the_rust_tests_job_has_its_own_cache_entry_fetches_every_target_and_keeps_its_evidence()
 {
    let workflow = landing_workflow();
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let text = job(&workflow, "rust-tests");
    let entries = matrix_entries(&text);
    for (entry, name) in entries.iter().zip(LINUX_LEG_NAMES) {
        assert_eq!(
            value_at(entry, 12, "cache").as_deref(),
            Some(name),
            "the {name} leg restores a cache entry other than its own"
        );
        assert_eq!(
            value_at(entry, 12, "fallback").as_deref(),
            Some("linux"),
            "the {name} leg does not start from the linux entry until its own is saved"
        );
    }
    let restore = steps_called(&text, "Restore the cargo cache");
    assert_eq!(
        restore.len(),
        1,
        "the job has not one step that restores the cache"
    );
    let inputs = inputs_of(&restore[0]).expect("the restore has inputs");
    assert_eq!(
        value_at(inputs, 10, "name").map(|value| compact(&value)),
        Some("${{matrix.cache}}".to_owned()),
        "the restore does not name the leg's entry"
    );
    assert_eq!(
        value_at(inputs, 10, "fallback-name").map(|value| compact(&value)),
        Some("${{matrix.fallback}}".to_owned()),
        "the restore does not name the entry to start from"
    );
    assert_eq!(
        value_at(&restore[0], 8, "uses").as_deref(),
        Some("./.github/actions/cargo-cache-restore"),
        "the restore is not made by the cache action"
    );
    assert!(
        position_of_id(&text, "cargo-cache").is_some(),
        "no step has the id cargo-cache"
    );
    let save = steps_called(&text, "Save the cargo cache");
    assert_eq!(
        save.len(),
        1,
        "the job has not one step that saves the cache"
    );
    assert!(
        save[0].contains("uses: ./.github/actions/cargo-cache-save")
            && save[0].contains("primary-key: ${{ steps.cargo-cache.outputs.primary-key }}"),
        "the save does not keep the key the restore returned"
    );
    for part in LINUX_PARTS {
        let steps = steps_on_leg(&text, part);
        let test = steps
            .iter()
            .position(|step| step.lines().next() == Some("      - name: Test"))
            .unwrap_or_else(|| panic!("the {part} leg has no Test step"));
        assert!(
            steps.iter().take(test).any(|step| {
                step.lines()
                    .any(|line| starts(line, "cargo fetch --locked"))
                    && !is_disabled(step)
                    && value_at(step, 8, "timeout-minutes").as_deref() == Some("10")
            }),
            "no step before the Test step fetches the crates of every target on the {part} leg"
        );
    }
    let first = steps_called(&text, "Keep the test evidence");
    let second = steps_called(&text, "Keep the test evidence, second try");
    assert_eq!(first.len(), 1, "the job has not one upload of its evidence");
    assert_eq!(
        second.len(),
        1,
        "the job has not a second try of the upload"
    );
    for step in [&first[0], &second[0]] {
        let inputs = inputs_of(step).expect("an upload has inputs");
        assert_eq!(
            value_at(inputs, 10, "name").map(|value| compact(&value)),
            Some("test-evidence-${{matrix.name}}".to_owned()),
            "the upload's artifact is not named for the leg"
        );
        assert_eq!(
            value_at(inputs, 10, "path").as_deref(),
            Some("${{ env.KR_TEST_ARTIFACTS_DIR }}"),
            "the upload keeps a directory other than the one the variable names"
        );
    }
}

/// The division's check script holds the three lists to the workspace: it passes its own cases, one
/// for each fault it names and one division that holds, and it passes on the workflow and the
/// workspace as they stand, in its three commands: the packages (`check`), the features each job
/// builds with against the whole workspace's (`features`) and the test targets that need a feature
/// (`targets`). A row that changes a list, the matrix or the script ends here.
#[test]
fn the_linux_test_division_holds_every_package_once() {
    let script = repository().join("scripts/check-linux-test-division.py");
    assert!(
        script.is_file(),
        "scripts/check-linux-test-division.py does not exist"
    );
    for arguments in [
        &["self-test"][..],
        &["check", "--locked"][..],
        &["features"][..],
        &["targets"][..],
    ] {
        let output = Command::new("python3")
            .arg(&script)
            .args(arguments)
            .current_dir(repository())
            .output()
            .expect("python3 runs");
        assert!(
            output.status.success(),
            "scripts/check-linux-test-division.py {arguments:?} ended {:?}:\n{}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // A table entry that no longer differs, or a test target that its job builds now, is a
        // note that the script prints and passes; here it fails, so that an entry that stands for
        // nothing, or a run that reads fewer jobs or targets than the table names, cannot pass.
        let printed = String::from_utf8_lossy(&output.stdout);
        let notes: Vec<&str> = printed
            .lines()
            .filter(|line| line.starts_with("note:"))
            .collect();
        assert!(
            notes.is_empty(),
            "scripts/check-linux-test-division.py {arguments:?} prints notes:\n{}",
            notes.join("\n")
        );
    }
}

/// The command line's `upgrade` suite and its Windows suite are test targets that every Linux test
/// job's build skips and the one workspace step skipped too, because their feature is on in no
/// `cargo test` of the workspace; `scripts/check-linux-test-division.py` names them with the job
/// that runs them instead. The contract script's `upgrade` function runs the whole of the first and
/// its `windows` function the whole of the second, each with the feature and a count of cases that
/// the run must reach, so that renaming or dropping either, or running one case of it in its place,
/// leaves no run of a suite that the check lists as run elsewhere.
#[test]
fn the_upgrade_suites_that_no_linux_test_job_builds_run_in_the_contract_script_with_their_feature()
{
    let script = fs::read_to_string(repository().join("scripts/contract-cases.sh"))
        .expect("the script that runs the contract cases");
    let commands = contract_commands(&script);
    for (function, target) in [("upgrade", "upgrade"), ("windows", "upgrade_windows")] {
        // The whole suite: a count of its cases that the run must reach, the feature, and nothing
        // after `--` but `--nocapture`, so that the run of one ignored case that `upgrade` also holds
        // cannot stand in for it.
        assert!(
            commands.iter().any(|(at, words)| at == function
                && words.first().map(String::as_str) == Some("--at-least")
                && runs_target(words, "kr-cli", target)
                && words
                    .windows(2)
                    .any(|pair| pair == ["--features", "upgrade-suite"])
                && words
                    .iter()
                    .map(String::as_str)
                    .skip_while(|word| *word != "--")
                    .skip(1)
                    .eq(["--nocapture"])),
            "`{function}` does not run the whole of kr-cli's `{target}` suite with `--features upgrade-suite` and a count its cases must reach"
        );
    }
}

/// KR-REQ-21.01, the second try of every evidence upload: the landing and conformance workflows
/// keep a job's evidence by the upload action, and a name lookup or a connection that fails for
/// a moment would fail a job whose every other step passed, hours of tests included. Each upload
/// is three steps of the workflow, the upload action named in the workflow so that the runner
/// fetches it when the job is set up: the first try, with its failure let pass; a pause of 60
/// seconds that runs only where the first try failed; and the second try, the same pinned action
/// with the same inputs, that runs only there too and whose failure fails the job. Thirteen copies
/// of that cannot drift: this holds the form of every one of them, in the two workflows and in
/// the proof workflow that exercises it: the three steps in that order, the keys each one has and
/// no other (so no `overwrite`, no retention, no second `continue-on-error`), the same full pin
/// and the same inputs in both tries, the condition of the first try as written for its site, the
/// conditions of the pause and the second try that follow from it, the pause's whole command
/// block (the warning and `sleep 60`, with no line before, between or after), and a limit on all
/// three steps or on none, equal on the two tries and long enough on the pause.
#[test]
fn every_evidence_upload_has_a_second_try_after_a_pause_and_fails_the_job_when_both_fail() {
    let mut counted = Vec::new();
    for (file, expected) in [
        ("core-ci.yml", 13),
        ("conformance.yml", 6),
        ("keep-evidence-test.yml", 3),
    ] {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(file))
            .expect("a workflow");
        let mut sites = 0_usize;
        for name in jobs_of(&workflow) {
            let steps = steps_of(&job(&workflow, &name));
            let uploads: Vec<usize> = (0..steps.len())
                .filter(|&at| {
                    value_at(&steps[at], 8, "uses")
                        .is_some_and(|uses| uses.starts_with("actions/upload-artifact@"))
                })
                .collect();
            assert!(
                uploads.len().is_multiple_of(2),
                "{file}: the {name} job has an upload that is not a first try and a second one"
            );
            let mut ids = Vec::new();
            for pair in uploads.chunks(2) {
                let (at, second_at) = (pair[0], pair[1]);
                let here = format!("{file}: the {name} job's upload at step {at}");
                assert_eq!(
                    second_at,
                    at + 2,
                    "{here} is not followed by the pause and then the second try"
                );
                let (first, pause, second) = (&steps[at], &steps[at + 1], &steps[at + 2]);
                let allowed =
                    |keys: Vec<String>, permitted: &[&str], required: &[&str], what: &str| {
                        assert!(
                            keys.iter().all(|key| permitted.contains(&key.as_str())),
                            "{here}: the {what} has a key beyond {permitted:?}: {keys:?}"
                        );
                        assert!(
                            required
                                .iter()
                                .all(|key| keys.iter().any(|found| found == key)),
                            "{here}: the {what} lacks one of {required:?}: {keys:?}"
                        );
                    };

                // The first try.
                allowed(
                    keys_at(first, 8),
                    &[
                        "name",
                        "id",
                        "if",
                        "continue-on-error",
                        "timeout-minutes",
                        "uses",
                        "with",
                    ],
                    &["name", "id", "continue-on-error", "uses", "with"],
                    "first try",
                );
                assert_eq!(
                    value_at(first, 8, "continue-on-error").as_deref(),
                    Some("true"),
                    "{here}: the first try does not let its failure pass to the second"
                );
                let id = value_at(first, 8, "id").expect("the first try has an id");
                assert!(
                    !ids.contains(&id),
                    "{here}: the id {id} is used twice in the job"
                );
                ids.push(id.clone());
                let written: Vec<_> = FIRST_TRIES
                    .iter()
                    .filter(|site| site.0 == file && site.1 == name && site.2 == id)
                    .collect();
                assert_eq!(
                    written.len(),
                    1,
                    "{here}: no condition is written for the first try {id} of this job"
                );
                assert_eq!(
                    own_condition(first, 8),
                    written[0].3.map(compact),
                    "{here}: the first try's condition is not the one written for its site"
                );
                let uses = value_at(first, 8, "uses").expect("the first try is made by an action");
                let (action, pin) = uses
                    .split_once('@')
                    .expect("an action is named with its pin");
                assert_eq!(action, "actions/upload-artifact", "{here}: another action");
                assert!(
                    pin.len() == 40 && pin.chars().all(|c| c.is_ascii_hexdigit()),
                    "{here}: the upload action is not pinned by its full commit"
                );
                assert_eq!(
                    keys_at(inputs_of(first).expect("a with"), 10),
                    ["name", "path", "if-no-files-found"],
                    "{here}: the first try's inputs are not the name, the path and the rule"
                );

                // The pause and the second try run only where the first try failed, and only
                // while the run is not cancelled where the first try ran under a condition.
                let retry = match own_condition(first, 8) {
                    None => format!("${{{{ steps.{id}.outcome == 'failure' }}}}"),
                    Some(_) => {
                        format!("${{{{ !cancelled() && steps.{id}.outcome == 'failure' }}}}")
                    }
                };

                // The pause.
                allowed(
                    keys_at(pause, 8),
                    &["name", "id", "if", "timeout-minutes", "shell", "run"],
                    &["name", "if", "shell", "run"],
                    "pause",
                );
                assert_eq!(
                    own_condition(pause, 8),
                    Some(compact(&retry)),
                    "{here}: the pause's condition"
                );
                assert_eq!(
                    value_at(pause, 8, "shell").as_deref(),
                    Some("bash"),
                    "{here}: the pause's shell"
                );
                assert_eq!(
                    commands_of(pause),
                    Some(vec![
                        "echo \"::warning title=Evidence not kept::The first try failed. Trying once more in 60 seconds.\"",
                        "sleep 60",
                    ]),
                    "{here}: the pause is not the warning and then sleep 60 and nothing else"
                );

                // The second try: the same action and the same inputs.
                allowed(
                    keys_at(second, 8),
                    &["name", "id", "if", "timeout-minutes", "uses", "with"],
                    &["name", "if", "uses", "with"],
                    "second try",
                );
                assert_eq!(
                    own_condition(second, 8),
                    Some(compact(&retry)),
                    "{here}: the second try's condition"
                );
                assert_eq!(
                    value_at(second, 8, "uses"),
                    Some(uses),
                    "{here}: the second try calls another action or pin"
                );
                assert_eq!(
                    inputs_of(second),
                    inputs_of(first),
                    "{here}: the second try's inputs are not the first try's"
                );

                // Limits: on all three or on none, the same on the two tries, and the pause long
                // enough for its sleep.
                let limit = |step: &str| {
                    value_at(step, 8, "timeout-minutes")
                        .map(|value| value.parse::<u32>().expect("minutes"))
                };
                match (limit(first), limit(pause), limit(second)) {
                    (None, None, None) => {}
                    (Some(tries), Some(waits), Some(again)) => {
                        assert_eq!(tries, again, "{here}: the two tries have different limits");
                        assert!(
                            waits >= 2,
                            "{here}: the pause's limit would cut its sleep of 60 seconds"
                        );
                    }
                    other => panic!(
                        "{here}: a limit on some of the three steps and not on all: {other:?}"
                    ),
                }
                sites += 1;
            }
        }
        counted.push((file, sites, expected));
    }
    assert_eq!(
        FIRST_TRIES.len(),
        counted.iter().map(|(_, sites, _)| sites).sum::<usize>(),
        "the table of first conditions names every evidence upload with a second try and no other"
    );
    for (file, sites, expected) in counted {
        assert_eq!(
            sites, expected,
            "{file}: the number of evidence uploads with a second try"
        );
    }
}

/// The paths of an upload step, in the order they are written: one `path:` value, or the lines of a
/// block under `path: |`.
fn upload_paths(step: &str) -> Vec<String> {
    let mut lines = inputs_of(step).unwrap_or_default().lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("          path:") else {
            continue;
        };
        let rest = rest.trim();
        if rest != "|" {
            return vec![rest.to_owned()];
        }
        let mut paths = Vec::new();
        for next in lines.by_ref() {
            match next.strip_prefix("            ") {
                Some(path) => paths.push(path.trim_end().to_owned()),
                None => break,
            }
        }
        return paths;
    }
    Vec::new()
}

/// KR-REQ-27.03: every evidence upload reads the directory that the variable names, and not a copy
/// of its value, so a run that moves the directory moves the upload with it; and each upload says
/// what it does where it finds no file, by the rule written for it below: it fails (`error`) where
/// the step's own writer always writes a file first, it warns (`warn`) where none does, since a job
/// that stopped at its build leaves nothing and that stop is already the job's failure, and the
/// test evidence of the three platform jobs and the native backend's evidence on the Linux leg of
/// the companion job ignore (`ignore`) an empty directory, as the comment above each of those
/// steps says.
#[test]
fn every_evidence_upload_keeps_the_directory_the_variable_names_and_says_what_it_does_without_a_file()
 {
    const WHOLE: &str = "${{ env.KR_TEST_ARTIFACTS_DIR }}";
    // The name of the first try, and the rule of both tries. The shell packages' patch sets and the
    // WSL acceptance's Linux set are build outputs, not evidence; each keeps a folder of its own.
    const RULES: [(&str, Option<&str>); 14] = [
        ("Keep the deployment legs' logs", Some("warn")),
        ("Keep the performance evidence", Some("error")),
        ("Keep the real-proxy evidence", Some("error")),
        ("Keep the test evidence", Some("ignore")),
        ("Keep the Android evidence", Some("error")),
        ("Keep the iOS evidence", Some("error")),
        ("Keep the desktop controls' evidence", Some("error")),
        ("Keep the native backend's evidence", Some("ignore")),
        ("Keep the end-to-end evidence", Some("error")),
        ("Publish the patch sets and identity records", None),
        ("Keep the set", None),
        ("Keep the result and the evidence", Some("error")),
        ("Keep the conformance summary", None),
        ("Keep the acceptance's own record", Some("warn")),
    ];
    let mut seen = 0;
    for file in ["core-ci.yml", "conformance.yml", "wsl-acceptance.yml"] {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(file))
            .expect("a workflow");
        for name in jobs_of(&workflow) {
            for step in steps_of(&job(&workflow, &name)) {
                let uses = value_at(&step, 8, "uses").unwrap_or_default();
                if !uses.starts_with("actions/upload-artifact@") {
                    continue;
                }
                let step_name = value_at(&step, 8, "name").expect("an upload has a name");
                let first = step_name.strip_suffix(", second try").unwrap_or(&step_name);
                let here = format!("{file}: the {name} job's step {step_name:?}");
                let rule = RULES
                    .iter()
                    .find(|(known, _)| *known == first)
                    .unwrap_or_else(|| panic!("{here} is an upload with no rule written for it"))
                    .1;
                let Some(rule) = rule else { continue };
                seen += 1;
                assert_eq!(
                    value_at(&step, 10, "if-no-files-found").as_deref(),
                    Some(rule),
                    "{here}: what it does where it finds no file"
                );
                let paths = upload_paths(&step);
                assert!(!paths.is_empty(), "{here}: no path");
                for path in &paths {
                    // An exclusion may name a pattern that holds in any folder (`!**/name/**`).
                    let excluded = path.strip_prefix('!');
                    let path = excluded.unwrap_or(path);
                    assert!(
                        path == WHOLE
                            || path.starts_with(&format!("{WHOLE}/"))
                            || (excluded.is_some() && path.starts_with("**/")),
                        "{here}: the path {path:?} is not inside the directory the variable names"
                    );
                }
                // The evidence of a job is the whole directory, but for the one directory that two
                // uploads of a job share between them: the deployment legs' logs by their names, and
                // the performance evidence by what is left.
                let split = first == "Keep the deployment legs' logs"
                    || first == "Keep the performance evidence";
                assert!(
                    split || paths.iter().any(|path| path == WHOLE),
                    "{here}: the path is not the directory the variable names"
                );
            }
        }
    }
    // Every site is read: the landing workflow's 24 uploads, the conformance workflow's 6 and the
    // WSL acceptance's one.
    assert_eq!(seen, 31, "the number of evidence uploads read");
}

/// KR-REQ-27.02, the WSL2 run: the release's WSL2 acceptance has a workflow of its own, started by
/// hand and by nothing else, that runs the acceptance script on a hosted Windows machine by a step
/// that is not disabled, because the landing workflow does not carry it. The Linux set that
/// acceptance installs is built by a job of its own on a hosted Linux machine, kept, and fetched
/// by the acceptance, each by a step that is not disabled and runs whenever its job does, and the
/// conformance document says where the workflow is.
#[test]
fn the_wsl2_acceptance_has_a_workflow_that_runs_its_script_on_windows() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/wsl-acceptance.yml"))
        .expect("the WSL2 acceptance workflow");
    let triggers = trigger_lines(&workflow);
    assert_eq!(
        triggers.first().copied(),
        Some("  workflow_dispatch:"),
        "the WSL2 acceptance is started by hand and by nothing else"
    );
    assert!(
        triggers[1..].iter().all(|line| line.starts_with("    ")),
        "the WSL2 acceptance has a trigger besides workflow_dispatch"
    );
    let text = job(&workflow, "acceptance");
    assert!(
        !is_disabled(&header(&text)),
        "the acceptance job is disabled or lets its failure pass"
    );
    assert_eq!(
        job_condition(&text),
        None,
        "the acceptance job runs under a condition"
    );
    assert!(
        text.contains("runs-on: windows-2025"),
        "the acceptance job has no hosted Windows runner"
    );
    for held in steps_running(&text, "scripts/e2e-wsl.sh") {
        assert!(
            !is_disabled(&held),
            "the step that runs the WSL2 acceptance is disabled"
        );
        assert_eq!(
            step_condition(&held),
            None,
            "the step that runs the WSL2 acceptance runs under a condition"
        );
    }

    // The set the acceptance installs in its distribution: built, kept and fetched.
    assert!(
        text.contains("needs: linux-set"),
        "the acceptance does not wait for the Linux set"
    );
    let set = job(&workflow, "linux-set");
    assert!(
        !is_disabled(&header(&set)),
        "the Linux set's job is disabled or lets its failure pass"
    );
    assert_eq!(
        job_condition(&set),
        None,
        "the Linux set's job runs under a condition"
    );
    assert!(
        set.contains("runs-on: ubuntu-24.04"),
        "the Linux set is not built on a hosted Linux machine"
    );
    for built in steps_running(&set, "cargo build --locked -p kr-cli") {
        assert!(
            !is_disabled(&built),
            "the step that builds the set is disabled"
        );
        assert_eq!(
            step_condition(&built),
            None,
            "the step that builds the set runs under a condition"
        );
    }
    for kept in steps_holding(&set, "name: wsl-linux-set") {
        assert!(
            !is_disabled(&kept),
            "the step that keeps the set is disabled"
        );
        assert_eq!(
            step_condition(&kept),
            None,
            "the step that keeps the set runs under a condition"
        );
        assert!(
            value_at(&kept, 8, "uses")
                .is_some_and(|action| action.starts_with("actions/upload-artifact@")),
            "the step that keeps the set is not made by the upload action"
        );
        assert_eq!(
            value_at(&kept, 10, "if-no-files-found").as_deref(),
            Some("error"),
            "the step that keeps the set does not fail when it kept nothing"
        );
    }
    for fetched in steps_holding(&text, "name: wsl-linux-set") {
        assert!(
            !is_disabled(&fetched),
            "the step that fetches the set is disabled"
        );
        assert_eq!(
            step_condition(&fetched),
            None,
            "the step that fetches the set runs under a condition"
        );
        assert!(
            value_at(&fetched, 8, "uses")
                .is_some_and(|action| action.starts_with("actions/download-artifact@")),
            "the step that fetches the set is not made by the download action"
        );
    }

    let document = fs::read_to_string(repository().join("docs/conformance/README.md"))
        .expect("the conformance document");
    assert!(
        document.contains("`wsl-acceptance`, started by hand"),
        "the conformance document does not say where the WSL2 acceptance is"
    );
}

/// The title of every case of a test file that is skipped off Windows (`it.skipIf(!windows)(...)`),
/// each as the file writes its literal, quotes included.
fn windows_only_titles(source: &str) -> Vec<String> {
    const CALL: &str = ".skipIf(!windows)(";
    let titles: Vec<String> = source
        .match_indices(CALL)
        .map(|(at, _)| {
            let word: String = source[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            assert!(
                word == "it" || word == "test",
                "a skipIf(!windows) on {word}, which this reads no title of"
            );
            let after = &source[at + CALL.len()..];
            let quote = after
                .chars()
                .next()
                .filter(|c| matches!(c, '\'' | '"' | '`'))
                .expect("a skipIf(!windows) case whose title is a string literal");
            let end = 1 + after[1..].find(quote).expect("the title's closing quote");
            let literal = &after[..=end];
            assert!(
                !literal.contains('\\'),
                "a title with an escape cannot be compared as text: {literal}"
            );
            literal.to_owned()
        })
        .collect();
    assert_eq!(
        titles.len(),
        source.matches("skipIf(!windows)").count(),
        "a skipIf(!windows) that is not a call on a case with a literal title"
    );
    titles
}

/// KR-REQ-27.03, the TypeScript reader on Windows: `artefacts-dir.test.ts` has cases that run only
/// on Windows and are skipped on every other platform, and a skipped case does not fail a run. The
/// landing workflow's Windows job runs the file in its `first` leg, after the step that installs
/// the packages, with Vitest's report written to a file, and a check reads that report and refuses
/// a run in which one of those cases is missing, skipped or failed. The check names every case the
/// file skips off Windows, by its title as the file writes it, so a case added to the file and not
/// to the check fails here. Unlike the cases above, this one reads what the step's command does:
/// that the check runs after Vitest whatever Vitest's exit was, and that the step then exits with
/// Vitest's own code if it was not zero.
#[test]
fn the_windows_job_runs_the_evidence_readers_windows_only_cases_and_checks_they_passed() {
    const TEST: &str = "pnpm -C apps/companion exec vitest run test/artefacts-dir.test.ts";
    const CHECK: &str = "node apps/companion/scripts/artefacts-dir-windows-cases.mjs";

    // The check names each of the file's Windows-only cases, on a line of its own.
    let source = fs::read_to_string(repository().join("apps/companion/test/artefacts-dir.test.ts"))
        .expect("the evidence directory reader's test file");
    let titles = windows_only_titles(&source);
    assert!(
        !titles.is_empty(),
        "the test file has no case that runs only on Windows"
    );
    let script = fs::read_to_string(
        repository().join("apps/companion/scripts/artefacts-dir-windows-cases.mjs"),
    )
    .expect("the check of the Windows-only cases");
    for title in &titles {
        assert!(
            script
                .lines()
                .any(|line| line.trim().trim_end_matches(',') == title),
            "the check does not name the Windows-only case {title}"
        );
    }

    // The Windows job's first leg runs the file once, after the packages are installed.
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let windows = job(&workflow, "windows");
    assert!(
        legs(&windows).iter().any(|leg| leg == "first"),
        "the Windows job has no first leg"
    );
    let running: Vec<String> = steps_of(&windows)
        .into_iter()
        .filter(|step| step.lines().any(|line| starts(line, TEST)))
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the number of steps of the Windows job that run the evidence reader's test file"
    );
    let step = &running[0];
    assert!(
        !is_disabled(step),
        "the step that runs the evidence reader's test file is disabled"
    );
    let condition = step_condition(step).expect("the step runs under a condition");
    assert_eq!(
        leg_named(&condition),
        Some(("first".to_owned(), false)),
        "the step does not run in the first leg"
    );
    assert!(
        condition.contains("!cancelled()"),
        "the step does not run after an earlier step failed"
    );
    assert!(
        steps_named(&condition)
            .iter()
            .any(|id| id == "install-packages"),
        "the step does not wait for the packages' installation"
    );
    let install = position_of_id(&windows, "install-packages")
        .expect("the Windows job has a step with the id install-packages");
    let steps = steps_of(&windows);
    assert!(
        steps[install]
            .lines()
            .any(|line| starts(line, "pnpm install --frozen-lockfile")),
        "the step with the id install-packages does not install the packages"
    );
    assert!(
        !is_disabled(&steps[install])
            && step_condition(&steps[install]).and_then(|when| leg_named(&when))
                == Some(("first".to_owned(), false)),
        "the installation is disabled or does not run in the first leg"
    );
    assert!(
        position_of_tool(&windows, TEST).is_some_and(|at| install < at),
        "the installation does not come before the step that runs the file"
    );

    // Vitest's report goes to a file, the check reads it, and Vitest's own exit is kept.
    let lines: Vec<&str> = step.lines().map(str::trim).collect();
    let at = |wanted: &dyn Fn(&str) -> bool| lines.iter().position(|line| wanted(line));
    let vitest = lines
        .iter()
        .position(|line| starts(line, TEST))
        .expect("the line that runs Vitest");
    assert!(
        lines[vitest].contains("--reporter=json")
            && lines[vitest].contains("\"--outputFile.json=$report\""),
        "Vitest does not write its JSON report to a file"
    );
    let kept = at(&|line| line == "$vitest = $LASTEXITCODE").expect("Vitest's exit is kept");
    let check = at(&|line| line.starts_with(CHECK) && line.ends_with("$report"))
        .expect("the check reads Vitest's report");
    let exits = at(&|line| line == "if ($vitest -ne 0) { exit $vitest }")
        .expect("the step exits with Vitest's exit when it is not zero");
    let cases = at(&|line| line == "$cases = $LASTEXITCODE").expect("the check's exit is kept");
    let last = at(&|line| line == "exit $cases").expect("the step exits with the check's exit");
    assert!(
        vitest < kept && kept < check && check < cases && cases < exits && exits < last,
        "Vitest's exit is kept right after it, the check runs next, and the step exits with Vitest's \
         exit if it is not zero and with the check's otherwise"
    );
}

/// The tests that start a daemon through the user's service manager stand down, and pass, on a
/// machine that has none. The Linux runs that report on the workspace's tests set
/// `KR_REQUIRE_SERVICE_MANAGER`, which turns that standing down into a failure, so that a runner
/// without a manager does not report those tests as passed without having run them.
#[test]
fn the_linux_runs_of_the_workspace_tests_require_a_user_service_manager() {
    let variable = "KR_REQUIRE_SERVICE_MANAGER: \"1\"";
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    // The suites that start a daemon through the manager are `kr-cli`'s, so the Test steps that run
    // them are the ones of the legs whose packages hold `-p kr-cli`.
    assert!(
        jobs_of(&landing).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let linux = job(&landing, "rust-tests");
    let holding: Vec<String> = matrix_legs(&linux)
        .into_iter()
        .filter(|leg| {
            leg.packages
                .windows(2)
                .any(|pair| pair[0] == "-p" && pair[1] == "kr-cli")
        })
        .map(|leg| leg.part)
        .collect();
    assert_eq!(
        holding.len(),
        1,
        "not one leg of the landing workflow's rust-tests job runs kr-cli"
    );
    let tests: Vec<String> = steps_running(&linux, LINUX_TEST_TOOL)
        .into_iter()
        .filter(|step| runs_on_leg(step, &holding[0]))
        .collect();
    assert_eq!(
        tests.len(),
        1,
        "the leg that runs kr-cli has not one step that runs its tests"
    );
    assert!(
        tests
            .iter()
            .all(|step| step.lines().any(|line| line.trim() == variable)),
        "the step of the landing workflow's rust-tests job that runs kr-cli's tests does not \
         require a user service manager"
    );
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    // In the job's own `env` map, so that every step that runs tests has it.
    assert!(
        job_environment(&job(&report, "linux"))
            .iter()
            .any(|line| line == variable),
        "the Linux job of the conformance workflow does not require a user service manager in its \
         own environment"
    );
}

/// The cases that mount a user-space filesystem, the cases that give a document to a second group
/// of the account, and the cases that start real containers, stand down, and pass, on a machine
/// that lacks what they need. The Linux runs that report on the workspace's tests set
/// `KR_REQUIRE_FUSE`, `KR_REQUIRE_SECOND_GROUP` and `KR_REQUIRE_CONTAINER_RUNTIME`, which turn that
/// standing down into a failure: the hosted Linux runner has all three, so a runner that loses one
/// does not report those cases as passed without having run them. The landing workflow's `rust`
/// job reads all three, through `kr-ipc` and `kr-transfer`, so its Test step sets all three; the
/// case that derives each job's variables from the packages that read them holds the two legs.
#[test]
fn the_linux_runs_of_the_workspace_tests_require_fuse_a_second_group_and_a_container_runtime() {
    let variables = [
        "KR_REQUIRE_FUSE: \"1\"",
        "KR_REQUIRE_SECOND_GROUP: \"1\"",
        "KR_REQUIRE_CONTAINER_RUNTIME: \"1\"",
    ];
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let tests = steps_called(&job(&landing, "rust"), "Test");
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let report_environment = job_environment(&job(&report, "linux"));
    for variable in variables {
        assert!(
            tests
                .iter()
                .all(|step| step.lines().any(|line| line.trim() == variable)),
            "the Test step of the landing workflow's rust job does not set {variable}"
        );
        assert!(
            report_environment.iter().any(|line| line == variable),
            "the Linux job of the conformance workflow does not set {variable} in its own \
             environment"
        );
    }
}

/// The cases that give a file a list of named users, and the cases that read the whole machine's
/// process table, stand down, and pass, in a namespace that leaves out what they need. The Linux
/// runs that report on the workspace's tests set `KR_REQUIRE_MAPPED_USERS` and
/// `KR_REQUIRE_INITIAL_PID_NAMESPACE`, which turn that standing down into a failure: the hosted
/// Linux runner maps every user and runs in the machine's own process namespace, so a runner that
/// loses one does not report those cases as passed without having run them. The landing workflow's
/// `rust` job reads both, through `kr-ipc`, `kr-transfer` and `kr-perf`, so its Test step sets
/// both; the case that derives each job's variables from the packages that read them holds three
/// lists of packages, the `rust` job's and the two test legs'.
#[test]
fn the_linux_runs_of_the_workspace_tests_require_mapped_users_and_the_initial_process_namespace() {
    let variables = [
        "KR_REQUIRE_MAPPED_USERS: \"1\"",
        "KR_REQUIRE_INITIAL_PID_NAMESPACE: \"1\"",
    ];
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let tests = steps_called(&job(&landing, "rust"), "Test");
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let report_environment = job_environment(&job(&report, "linux"));
    for variable in variables {
        assert!(
            tests
                .iter()
                .all(|step| step.lines().any(|line| line.trim() == variable)),
            "the Test step of the landing workflow's rust job does not set {variable}"
        );
        assert!(
            report_environment.iter().any(|line| line == variable),
            "the Linux job of the conformance workflow does not set {variable} in its own \
             environment"
        );
    }
}

/// The cases that give a document to a second group of the account stand down, and pass, on a
/// machine whose account has none that the host lets a file be given to. The hosted macOS runner's
/// account has several, so the step of the landing workflow's macOS job that runs the workspace's
/// tests sets `KR_REQUIRE_SECOND_GROUP`, and a runner that loses them does not report those cases
/// as passed without having run them. It leaves `KR_REQUIRE_CONTAINER_RUNTIME` unset: that runner
/// has no container runtime, and the step leaves out the cases that start containers by name.
#[test]
fn the_macos_runs_of_the_workspace_tests_require_a_second_group_and_no_container_runtime() {
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let tests = steps_running(
        &job(&landing, "macos"),
        "cargo test --locked ${{ matrix.packages }}",
    );
    assert!(
        tests.iter().all(|step| step
            .lines()
            .any(|line| line.trim() == "KR_REQUIRE_SECOND_GROUP: \"1\"")),
        "the step of the landing workflow's macOS job that runs the workspace's tests does not set \
         KR_REQUIRE_SECOND_GROUP"
    );
    assert!(
        tests
            .iter()
            .all(|step| !step.contains("KR_REQUIRE_CONTAINER_RUNTIME")),
        "the step of the landing workflow's macOS job that runs the workspace's tests requires a \
         container runtime, which that runner does not have"
    );
}

/// The cases that give a document to a second group of the account stand down, and are reported as
/// skipped, on a machine whose account has none that the host lets a file be given to. The
/// conformance report's macOS job runs on the same hosted runner as the landing workflow's macOS
/// job, whose account has several, so the job sets `KR_REQUIRE_SECOND_GROUP` in its own environment
/// for every step, and a runner that loses them does not report the run green without those cases
/// having made their assertions. It leaves `KR_REQUIRE_CONTAINER_RUNTIME` unset: that runner has no
/// container runtime.
#[test]
fn the_macos_run_of_the_conformance_report_requires_a_second_group_and_no_container_runtime() {
    let variable = "KR_REQUIRE_SECOND_GROUP: \"1\"";
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let environment = job_environment(&job(&report, "macos"));
    assert!(
        environment.iter().any(|line| line == variable),
        "the macOS job of the conformance workflow does not set {variable} in its own environment"
    );
    assert!(
        !environment
            .iter()
            .any(|line| line.starts_with("KR_REQUIRE_CONTAINER_RUNTIME")),
        "the macOS job of the conformance workflow requires a container runtime, which that runner \
         does not have"
    );
}

/// KR-REQ-21.01, the cases that run against a real squid proxy. Ten keyed cases of four targets are
/// left out of an ordinary run, because they name a proxy in the environment, and the landing
/// workflow runs them in a job of its own on a hosted Linux machine. The job installs squid and
/// fails there unless the program is the build the proxies need, by a step that has no condition
/// and is not disabled, so a runner that cannot give one fails the job and no case is left out for
/// want of it. It then runs `scripts/real-proxy-cases.sh` by a step that is not disabled either.
/// The script holds each target to the number of cases its command names, which this holds to the
/// number of names on the line, so that a command that matches no case fails and does not pass
/// empty. What the script keeps is the directory that the job's upload takes.
#[test]
fn the_real_proxy_cases_run_in_a_job_that_fails_without_squid_and_without_the_cases() {
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let proxy = job(&landing, "real-proxy");

    let head = header(&proxy);
    assert_eq!(
        value_at(&head, 4, "runs-on").as_deref(),
        Some("ubuntu-24.04"),
        "the real-proxy job runs on another runner"
    );
    assert!(
        job_condition(&proxy).is_none(),
        "the real-proxy job has a condition: it runs at every event of the workflow"
    );
    assert!(
        !is_disabled(&head),
        "the real-proxy job is skipped or lets its failure pass"
    );
    assert!(
        value_at(&head, 4, "timeout-minutes").is_some(),
        "the real-proxy job has no limit of its own"
    );

    let kept = |step: &str, what: &str| {
        assert!(
            !is_disabled(step),
            "the {what} step is skipped or lets its failure pass"
        );
        assert!(
            step_condition(step).is_none(),
            "the {what} step has a condition: it must run whenever the job gets to it"
        );
        assert!(
            value_at(step, 8, "timeout-minutes").is_some(),
            "the {what} step has no limit"
        );
    };

    let install = steps_running(&proxy, "scripts/apt-install.sh");
    assert_eq!(install.len(), 1, "one step installs squid");
    kept(&install[0], "squid install");
    let commands = commands_of(&install[0]).expect("the install step has a run block");
    assert_eq!(
        commands.first().copied(),
        Some("set -euo pipefail"),
        "a failed install does not end the step"
    );
    let at = |line: &str| commands.iter().position(|command| *command == line);
    let installed = at("bash scripts/apt-install.sh --deadline 480 squid-openssl")
        .expect("the install step installs the OpenSSL build of squid");
    let checked = at("bash scripts/real-proxy.sh check")
        .expect("the install step does not check the program it installed");
    assert!(installed < checked, "the check comes before the install");

    let run = steps_running(&proxy, "scripts/real-proxy-cases.sh");
    assert_eq!(run.len(), 1, "one step runs the real-proxy cases");
    kept(&run[0], "real-proxy cases");
    assert_eq!(
        value_at(&run[0], 8, "run").as_deref(),
        Some("bash scripts/real-proxy-cases.sh"),
        "the step that runs the real-proxy cases runs more or less than the script"
    );
    let install_at = position_of_tool(&proxy, "scripts/apt-install.sh").expect("the install step");
    let run_at = position_of_tool(&proxy, "scripts/real-proxy-cases.sh").expect("the run step");
    let keep_at =
        position_of_id(&proxy, "keep-the-real-proxy-evidence").expect("the evidence upload");
    assert!(
        install_at < run_at && run_at < keep_at,
        "the steps are not the install, the cases and then the upload"
    );

    // The upload takes the directory the script writes to, and the directory is the one the
    // workflow names for every job's evidence.
    let directory = "/tmp/kr-test-artifacts";
    assert!(
        landing.contains(&format!("KR_TEST_ARTIFACTS_DIR: {directory}")),
        "the workflow does not name the evidence directory"
    );
    assert_eq!(
        steps_holding(&proxy, "path: ${{ env.KR_TEST_ARTIFACTS_DIR }}").len(),
        2,
        "the first try and the second try of the upload do not both take the evidence directory"
    );
    let script = fs::read_to_string(repository().join("scripts/real-proxy-cases.sh"))
        .expect("the script that runs the real-proxy cases");
    assert!(
        script.contains("kr_artifacts_dir\nevidence=\"$kr_artifacts/real-proxy\"\n"),
        "the script does not keep its evidence in the real-proxy folder of the evidence directory"
    );

    // Each target's command names as many cases as the count it is held to.
    let commands: Vec<Vec<&str>> = script
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("expect "))
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert!(!commands.is_empty(), "the script runs no target's cases");
    for words in commands {
        let held: usize = words[1]
            .parse()
            .expect("the count of cases a target is held to");
        let exact = words
            .iter()
            .position(|word| *word == "--exact")
            .expect("a target is run by the names of its cases");
        assert!(
            words.contains(&"--ignored"),
            "{}: the cases are ignored ones",
            words[2..].join(" ")
        );
        let named = words[exact + 1..]
            .iter()
            .take_while(|word| !word.starts_with("--"))
            .count();
        assert_eq!(
            named,
            held,
            "{}: the count a target is held to is not the number of cases it names",
            words[2..].join(" ")
        );
    }
}

/// A job that runs the retained_surface suite: its workflow file, its name, the command that starts
/// the workspace's tests when the job does not name the suite, the package that installs the cross
/// compiler, and the condition its install step runs under.
type SuiteJob<'a> = (String, String, Option<&'a str>, &'a str, Option<&'a str>);

/// `kr-cli`'s retained_surface suite checks the workspace for x86_64-pc-windows-gnu. The build
/// scripts in that build that compile C look for `x86_64-w64-mingw32-gcc`, and the companion
/// application's looks for `x86_64-w64-mingw32-windres`; no hosted runner image has them, so
/// without them the suite's Windows build fails. Each job that runs the suite installs them before
/// its test step, by one step that is not disabled and runs on every leg that runs the suite. Some
/// jobs run it as part of the workspace's tests, which hold it without naming it, so those are
/// listed: in the landing workflow, the rust-tests job's `tests-3` leg and the macOS job's
/// `tests-2` leg, each of which holds `kr-cli`; in the conformance workflow, the linux and macos jobs, whose plan runs the workspace's
/// tests. The others are found by what their steps run, in every workflow: a `cargo test` of the
/// suite's target, or the contract script's `fast` mode, which runs the suite. The package-release
/// workflow's release job needs none: its cut's check sets `KR_RELEASE_TREE`, so the suite reads
/// the release's source and builds nothing for Windows.
#[test]
fn the_jobs_that_run_the_retained_surface_suite_install_the_windows_cross_compiler_first() {
    // The suite is `kr-cli`'s, so in the landing workflow the job that runs it among the workspace's
    // tests is the leg of the `rust-tests` job that holds `kr-cli`; the `rust` job runs it in the
    // step `A level is one surface`, which another case holds to its set-up.
    assert!(
        jobs_of(&landing_workflow())
            .iter()
            .any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    // The jobs that run the workspace's tests: the command that starts them, which holds the suite.
    let mut jobs: Vec<SuiteJob> = [
        (
            "core-ci.yml",
            "rust-tests",
            LINUX_TEST_TOOL,
            "gcc-mingw-w64-x86-64",
            Some("${{ matrix.part == 'tests-3' }}"),
        ),
        (
            "core-ci.yml",
            "macos",
            "cargo test --locked ${{ matrix.packages }} --no-fail-fast --",
            "brew install mingw-w64",
            Some("${{ matrix.part == 'tests-2' }}"),
        ),
        (
            "conformance.yml",
            "linux",
            "scripts/run-conformance.sh",
            "gcc-mingw-w64-x86-64",
            None,
        ),
        (
            "conformance.yml",
            "macos",
            "scripts/run-conformance.sh",
            "brew install mingw-w64",
            None,
        ),
    ]
    .into_iter()
    .map(|(file, name, tests, package, when)| {
        (file.to_owned(), name.to_owned(), Some(tests), package, when)
    })
    .collect();

    // The jobs that name the suite in what they run, in every workflow. The contract script's `fast`
    // mode runs it, and the script is read so that a mode that stopped running it finds no job.
    let script = fs::read_to_string(repository().join("scripts/contract-cases.sh"))
        .expect("the script that runs the contract cases");
    assert!(
        contract_commands(&script)
            .iter()
            .any(|(mode, words)| mode == "fast" && runs_target(words, "kr-cli", "retained_surface")),
        "the contract script's fast mode does not run the retained_surface suite"
    );
    let mut named = 0;
    let mut files: Vec<String> = fs::read_dir(repository().join(".github/workflows"))
        .expect("the workflows")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|file| file.ends_with(".yml"))
        .collect();
    files.sort();
    for file in files {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(&file))
            .unwrap_or_else(|error| panic!("{file}: {error}"));
        for name in job_names(&workflow) {
            let text = job(&workflow, &name);
            if position_of_line(&text, names_the_retained_surface_suite).is_none()
                || jobs.iter().any(|(f, n, ..)| *f == file && *n == name)
            {
                continue;
            }
            let runner = value_at(&header(&text), 4, "runs-on").expect("the job's runner");
            let package = if runner.starts_with("ubuntu-") {
                "gcc-mingw-w64-x86-64"
            } else if runner.starts_with("macos-") {
                "brew install mingw-w64"
            } else {
                panic!(
                    "{file}: the {name} job runs the suite on {runner}, for which no cross compiler is known"
                )
            };
            named += 1;
            jobs.push((file.clone(), name, None, package, None));
        }
    }
    assert!(named > 0, "no job names the suite in what it runs");

    for (file, name, tests, package, when) in jobs {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(&file))
            .unwrap_or_else(|error| panic!("{file}: {error}"));
        let text = job(&workflow, &name);
        let installs: Vec<String> = steps_of(&text)
            .into_iter()
            .filter(|step| step.contains(package))
            .collect();
        assert_eq!(
            installs.len(),
            1,
            "{file}: the {name} job has not one step that installs the cross compiler"
        );
        assert!(
            !is_disabled(&installs[0]),
            "{file}: the {name} job's step that installs the cross compiler is disabled or lets its failure pass"
        );
        assert_eq!(
            step_condition(&installs[0]),
            when.map(compact),
            "{file}: the {name} job's step that installs the cross compiler runs under a condition other than {when:?}"
        );
        let installed = steps_of(&text)
            .iter()
            .position(|step| *step == installs[0])
            .expect("the install step is a step of the job");
        let tested = match tests {
            Some(tests) => position_of_tool(&text, tests),
            None => position_of_line(&text, names_the_retained_surface_suite),
        }
        .expect("the step that runs the tests");
        assert!(
            installed < tested,
            "{file}: the {name} job runs its tests before it installs the cross compiler"
        );
    }
    // The suite is `kr-cli`'s, so the legs of the macOS job that run it are the legs whose
    // packages hold `-p kr-cli`, and the install step runs on those and on no other.
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let text = job(&workflow, "macos");
    let install = steps_holding(&text, "brew install mingw-w64").remove(0);
    let matrix = matrix_legs(&text);
    let holding: Vec<&str> = matrix
        .iter()
        .filter(|leg| {
            leg.packages
                .windows(2)
                .any(|pair| pair[0] == "-p" && pair[1] == "kr-cli")
        })
        .map(|leg| leg.part.as_str())
        .collect();
    assert!(
        !holding.is_empty(),
        "no leg of the macOS job has `-p kr-cli` in its packages"
    );
    let installing: Vec<&str> = matrix
        .iter()
        .filter(|leg| runs_on_leg(&install, &leg.part))
        .map(|leg| leg.part.as_str())
        .collect();
    assert_eq!(
        installing, holding,
        "the legs of the macOS job that install the cross compiler are not the legs whose packages hold `-p kr-cli`"
    );
    // The same for the Linux job's legs. The `rust` job installs the cross compiler too, in one
    // step that runs on every run and stands before the step `A level is one surface`, which runs
    // the suite through the level's checks; no package of its list starts the suite among its tests.
    let linux = job(&workflow, "rust-tests");
    let install = steps_holding(&linux, "gcc-mingw-w64-x86-64").remove(0);
    let holding: Vec<String> = matrix_legs(&linux)
        .into_iter()
        .filter(|leg| {
            leg.packages
                .windows(2)
                .any(|pair| pair[0] == "-p" && pair[1] == "kr-cli")
        })
        .map(|leg| leg.part)
        .collect();
    assert_eq!(
        holding.len(),
        1,
        "not one leg of the rust-tests job has `-p kr-cli` in its packages"
    );
    let installing: Vec<String> = LINUX_PARTS
        .into_iter()
        .filter(|part| runs_on_leg(&install, part))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        installing, holding,
        "the legs of the rust-tests job that install the cross compiler are not the legs whose packages hold `-p kr-cli`"
    );
    let rust = job(&workflow, "rust");
    let installs = steps_holding(&rust, "gcc-mingw-w64-x86-64");
    assert_eq!(
        installs.len(),
        1,
        "the rust job has not one step that installs the Windows cross compiler"
    );
    assert!(
        !is_disabled(&installs[0]) && step_condition(&installs[0]).is_none(),
        "the rust job's step that installs the Windows cross compiler is disabled or runs under a condition"
    );
    let installed = steps_of(&rust)
        .iter()
        .position(|step| *step == installs[0])
        .expect("the install step is a step of the job");
    assert!(
        position_called(&rust, "A level is one surface").is_some_and(|level| installed < level),
        "the rust job installs the Windows cross compiler after the step `A level is one surface`"
    );
}

/// The programs `kr-cli`'s startup suite looks for beside its test program, by name, each once, in
/// the order it first names them. A `cargo test -p kr-cli` builds none of them, and the suite fails
/// when one is not there.
fn programs_the_startup_suite_looks_for() -> Vec<String> {
    let suite = fs::read_to_string(repository().join("crates/kr-cli/tests/startup.rs"))
        .expect("the startup suite");
    let mut programs: Vec<String> = Vec::new();
    for line in suite.lines() {
        let Some(name) = line.trim().strip_prefix("beside_this_test(\"") else {
            continue;
        };
        let name = name.split('"').next().unwrap_or_default().to_owned();
        if !programs.contains(&name) {
            programs.push(name);
        }
    }
    programs
}

/// The step of the `rust-tests` job that runs `kr-cli`'s stub-daemon cases by name runs after a failed step too,
/// so it cannot count on the test step before it having built what the cases start: the suite looks
/// for the held daemon and the worker beside its test program, and `cargo test -p kr-cli` builds
/// neither. The step builds each program the suite looks for, by the command the suite's own
/// message gives, in the same step and before the command that runs the cases.
#[test]
fn the_rust_jobs_stub_daemon_step_builds_the_programs_its_cases_start_before_it_runs_them() {
    let builds = [
        (
            "kr-controller-held",
            "cargo build --locked -p kr-controller --features testing --bin kr-controller-held",
        ),
        ("kr-worker", "cargo build --locked -p kr-worker"),
    ];
    assert_eq!(
        programs_the_startup_suite_looks_for(),
        builds.map(|(program, _)| program),
        "the startup suite looks for other programs than the step builds"
    );
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    // The step stands in the `rust-tests` job, on the leg that has `kr-cli`.
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    let text = job(&workflow, "rust-tests");
    let steps: Vec<String> = steps_of(&text)
        .into_iter()
        .filter(|step| {
            step.lines().any(|line| {
                runs_cargo_test(line)
                    && line
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .windows(2)
                        .any(|pair| pair == ["--test", "startup"])
            })
        })
        .collect();
    assert_eq!(
        steps.len(),
        1,
        "the rust-tests job has not one step that runs the startup suite"
    );
    assert!(
        !is_disabled(&steps[0]),
        "the rust-tests job's step that runs the startup suite is disabled or lets its failure pass"
    );
    assert!(
        steps_of(&job(&workflow, "rust"))
            .iter()
            .all(|step| !step.contains("--test startup")),
        "the rust job still runs the startup suite"
    );
    let lines: Vec<&str> = steps[0].lines().map(str::trim).collect();
    let runs = lines
        .iter()
        .position(|line| line.contains("--test startup"))
        .expect("the line that runs the startup suite");
    for (program, command) in builds {
        assert!(
            lines[..runs].contains(&command),
            "{program}: the rust-tests job's step that runs the startup suite does not build it first, by `{command}`"
        );
    }
}

/// The Windows contract job builds the release before from its own commit, in an environment that
/// leaves out this run's settings so that the older tree builds with its own. A hosted run of that
/// build, with Cargo's defaults (debug information, incremental artefacts and one job for each
/// processor), failed with "The paging file is too small for this operation to complete" (os error
/// 1455). The workflow turns off debug information and incremental artefacts for every job, the
/// step that runs the case limits the jobs to two, and the build carries those three settings by
/// name.
#[test]
fn the_release_before_is_built_in_the_windows_contract_job_without_debug_information_and_with_two_jobs()
 {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    assert_eq!(
        value_at(&workflow, 2, "CARGO_PROFILE_DEV_DEBUG").as_deref(),
        Some("\"0\""),
        "the workflow does not turn off debug information for its dev profile"
    );
    assert_eq!(
        value_at(&workflow, 2, "CARGO_INCREMENTAL").as_deref(),
        Some("\"0\""),
        "the workflow does not turn off incremental builds"
    );
    let steps = steps_running(
        &job(&workflow, "contract-tests-windows"),
        "scripts/contract-cases.sh windows",
    );
    assert_eq!(
        steps.len(),
        1,
        "the Windows contract job has not one step that runs the Windows case"
    );
    assert_eq!(
        value_at(&steps[0], 10, "CARGO_BUILD_JOBS").as_deref(),
        Some("\"2\""),
        "the step that runs the Windows case does not limit the build to two jobs"
    );
    let suite = fs::read_to_string(repository().join("crates/kr-cli/tests/upgrade_windows.rs"))
        .expect("the Windows upgrade suite");
    let build = suite
        .split("fn build_previous")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("the function that builds the release before");
    for name in [
        "CARGO_PROFILE_DEV_DEBUG",
        "CARGO_INCREMENTAL",
        "CARGO_BUILD_JOBS",
    ] {
        assert!(
            build.contains(&format!("\"{name}\"")),
            "{name}: the release before's build does not carry it from the environment"
        );
    }
}

/// Where in the job's steps the first step stands that has a line `runs` accepts.
fn position_of_line(job: &str, runs: fn(&str) -> bool) -> Option<usize> {
    steps_of(job).iter().position(|step| step.lines().any(runs))
}

/// Whether a line of a step runs the retained_surface suite by naming it: a `cargo test` of its test
/// target, or the contract script's `fast` mode. A step that runs the workspace's tests does not
/// name it.
fn names_the_retained_surface_suite(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    starts(line, "scripts/contract-cases.sh fast")
        || (runs_cargo_test(line)
            && words
                .windows(2)
                .any(|pair| pair == ["--test", "retained_surface"]))
}

/// The commands `scripts/contract-cases.sh` runs through `expect`, each as its words, by the
/// function that runs them. A line that ends in a backslash goes on in the next.
fn contract_commands(script: &str) -> Vec<(String, Vec<String>)> {
    let mut joined: Vec<String> = Vec::new();
    let mut pending = String::new();
    for line in script.lines() {
        let line = line.trim();
        match line.strip_suffix('\\') {
            Some(part) => {
                pending.push_str(part);
                pending.push(' ');
            }
            None => {
                pending.push_str(line);
                joined.push(std::mem::take(&mut pending));
            }
        }
    }
    let mut function = String::new();
    let mut commands = Vec::new();
    for line in joined {
        if let Some(name) = line.strip_suffix("() {") {
            function = name.to_owned();
        } else if let Some(command) = line.strip_prefix("expect ") {
            commands.push((
                function.clone(),
                command.split_whitespace().map(str::to_owned).collect(),
            ));
        }
    }
    commands
}

/// Whether a command of the contract script runs the test target `target` of `package`, or its
/// library for `--lib`.
fn runs_target(words: &[String], package: &str, target: &str) -> bool {
    let has = |wanted: &[&str]| {
        words
            .windows(wanted.len())
            .any(|window| window.iter().map(String::as_str).eq(wanted.iter().copied()))
    };
    has(&["-p", package])
        && if target == "--lib" {
            has(&["--lib"])
        } else {
            has(&["--test", target])
        }
}

/// The files that can hold the case `name` of a command that runs `package`'s `target`: for a
/// library case `module::tests::name` or `module::submodule::tests::name`, the file of the innermost
/// module and of each module that holds it; for a test target, its file and the files of the folder
/// it has beside it.
fn files_of_cases(package: &str, target: &str, name: &str) -> Vec<PathBuf> {
    let root = repository().join("crates").join(package);
    if target == "--lib" {
        let mut modules: Vec<&str> = name.split("::").collect();
        modules.pop();
        modules.retain(|part| *part != "tests");
        return (1..=modules.len())
            .rev()
            .flat_map(|depth| {
                let path = root.join("src").join(modules[..depth].join("/"));
                [path.with_extension("rs"), path.join("mod.rs")]
            })
            .collect();
    }
    let tests = root.join("tests");
    let mut files = vec![tests.join(format!("{target}.rs"))];
    if let Ok(entries) = fs::read_dir(tests.join(target)) {
        files.extend(entries.flatten().map(|entry| entry.path()));
    }
    files
}

/// A boundary of the contract cases: what it is, the function of the script that holds it and the
/// packages and test targets that hold it there.
type Boundary<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

/// KR-REQ-04.21, contract tests for installed apps, live workers and plugins. A build of one release
/// meets builds of other releases at five boundaries: an installed app and the host, a client and a
/// daemon or a worker, a forwarder and a worker, a worker and a plugin host, and a published plugin
/// and the host. The landing workflow runs the cases for each in a job of its own on a hosted Linux machine, and the upgrade
/// suite's Windows case in another on a hosted Windows machine. A job has no `needs`, so it runs
/// beside the rust job. Each step that runs the script is not disabled, has a limit and has no
/// condition, except that the upgrade suite also runs after the cases before it failed. The steps'
/// limits, with 30 minutes for the steps that have none, fit inside the job's limit, which is under
/// the 360 minutes GitHub allows. The script runs a command for each boundary in the function that
/// holds it, each command names a test target or library that exists, and each case it names with
/// `--exact` exists in that target and is named once.
/// A command that runs a whole target names how many cases it passes at least.
#[test]
fn the_contract_cases_for_installed_apps_live_workers_and_plugins_run_in_jobs_of_their_own() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let script = fs::read_to_string(repository().join("scripts/contract-cases.sh"))
        .expect("the script that runs the contract cases");

    let minutes = |text: &str, indent: usize| {
        value_at(text, indent, "timeout-minutes").and_then(|value| value.parse::<u32>().ok())
    };
    for (name, runner, modes) in [
        ("contract-tests", "ubuntu-24.04", vec!["fast", "upgrade"]),
        ("contract-tests-windows", "windows-2025", vec!["windows"]),
    ] {
        let text = job(&workflow, name);
        let head = header(&text);
        assert_eq!(
            value_at(&head, 4, "runs-on").as_deref(),
            Some(runner),
            "{name} runs on another runner"
        );
        assert!(job_condition(&text).is_none(), "{name} has a condition");
        assert!(
            !is_disabled(&head),
            "{name} is skipped or lets its failure pass"
        );
        assert!(
            value_at(&head, 4, "needs").is_none() && !head.contains("\n    needs:"),
            "{name} waits for another job"
        );
        let job_limit = minutes(&head, 4).unwrap_or_else(|| panic!("{name} has no limit"));
        assert!(
            job_limit < 360,
            "{name}: {job_limit} is not under GitHub's 360 minutes"
        );

        let mut total = 0;
        for mode in &modes {
            let command = format!("bash scripts/contract-cases.sh {mode}");
            let steps: Vec<String> = steps_of(&text)
                .into_iter()
                .filter(|step| value_at(step, 8, "run").as_deref() == Some(command.as_str()))
                .collect();
            assert_eq!(steps.len(), 1, "{name}: one step runs `{command}`");
            let step = &steps[0];
            assert!(
                !is_disabled(step),
                "{name}: the {mode} step is skipped or lets its failure pass"
            );
            let condition = step_condition(step);
            if *mode == "upgrade" {
                assert_eq!(
                    condition.as_deref(),
                    Some("${{!cancelled()}}"),
                    "the upgrade suite does not run after the cases before it failed"
                );
            } else {
                assert!(
                    condition.is_none(),
                    "{name}: the {mode} step has a condition"
                );
            }
            total +=
                minutes(step, 8).unwrap_or_else(|| panic!("{name}: the {mode} step has no limit"));
        }
        // The steps without a limit of their own (the checkout, the toolchain and the disk) and
        // the other steps' limits leave the job a margin.
        let others: u32 = steps_of(&text)
            .iter()
            .filter(|step| {
                !modes.iter().any(|mode| {
                    value_at(step, 8, "run").as_deref()
                        == Some(format!("bash scripts/contract-cases.sh {mode}").as_str())
                })
            })
            .filter_map(|step| minutes(step, 8))
            .sum();
        assert!(
            total + others + 30 <= job_limit,
            "{name}: the steps' limits ({total} and {others}) and 30 minutes for the steps with none do not fit in {job_limit}"
        );
    }

    // Each boundary has a command in the function that runs it.
    let commands = contract_commands(&script);
    let boundaries: [Boundary; 7] = [
        (
            "an installed app and the surfaces, frames and majors of the releases a build retains",
            "fast",
            &[
                ("kr-protocol", "retained"),
                ("kr-protocol", "public_majors"),
                ("kr-cli", "retained_surface"),
                ("kr-client", "release_check"),
                ("kr-client", "network_chunks"),
            ],
        ),
        (
            "a client and a daemon or a worker of another release or another major",
            "fast",
            &[
                ("kr-cli", "bridge"),
                ("kr-cli", "startup"),
                ("kr-cli", "lifecycle"),
                ("kr-cli", "kept_answers"),
                ("kr-protocol", "contracts"),
            ],
        ),
        (
            "a forwarder and a worker of the release before, from the frames, the registration and the hello it recorded",
            "fast",
            &[
                ("kr-hook", "channel"),
                ("kr-hook", "registration"),
                ("kr-worker", "channels"),
                ("kr-worker", "--lib"),
            ],
        ),
        (
            "a worker and a plugin host of the release before or of another protocol",
            "fast",
            &[
                ("kr-plugin-service", "retained_host_frames"),
                ("kr-plugin-service", "--lib"),
            ],
        ),
        (
            "a published plugin whose SDK range does not take this host, and the released packages the repository keeps",
            "fast",
            &[
                ("kr-plugin-sdk", "sdk_range_first"),
                ("kr-plugin-catalogue", "catalogue"),
                ("kr-hook", "fixtures"),
                ("kr-worker", "bundled_codex"),
            ],
        ),
        (
            "an installed app, a client, a worker and a plugin host beside the release before",
            "upgrade",
            &[("kr-cli", "upgrade")],
        ),
        (
            "a Windows host that ran the release before in place",
            "windows",
            &[("kr-cli", "upgrade_windows")],
        ),
    ];
    for (boundary, function, targets) in boundaries {
        for (package, target) in targets {
            assert!(
                commands
                    .iter()
                    .any(|(at, words)| at == function && runs_target(words, package, target)),
                "no command of `{function}` holds {boundary}: {package} {target}"
            );
        }
    }
    // Each case that reads a frame the release before recorded is named by a command of `fast`.
    for (package, target, case) in [
        (
            "kr-hook",
            "channel",
            "kr_req_12_18_the_frames_of_a_worker_of_the_release_before_cross_as_it_wrote_and_read_them",
        ),
        (
            "kr-hook",
            "registration",
            "the_registration_a_worker_of_the_release_before_wrote_is_read_whole_and_names_its_release",
        ),
        (
            "kr-hook",
            "registration",
            "the_hello_this_forwarder_writes_has_the_members_of_the_one_the_release_before_wrote",
        ),
        (
            "kr-worker",
            "channels",
            "kr_req_12_18_an_answer_goes_out_on_the_channel_as_the_applications_verdict",
        ),
        (
            "kr-worker",
            "--lib",
            "broker::attach::tests::the_hello_a_forwarder_of_the_release_before_wrote_is_read_as_it_always_was",
        ),
    ] {
        assert!(
            commands.iter().any(|(at, words)| at == "fast"
                && runs_target(words, package, target)
                && words.iter().any(|word| word == case)),
            "`fast` does not name {case}, a case of {package} {target} that reads a frame the release before recorded"
        );
    }
    for function in ["upgrade", "windows"] {
        let suites: Vec<String> = commands
            .iter()
            .filter(|(at, _)| at == function)
            .map(|(_, words)| words.join(" "))
            .collect();
        assert!(!suites.is_empty(), "`{function}` runs no suite");
        for suite in suites {
            assert!(
                suite.contains("--features upgrade-suite"),
                "`{function}` runs a suite that builds only with its feature without it: {suite}"
            );
        }
    }

    // Every target and every named case exists, and no case is named twice.
    assert!(!commands.is_empty(), "the script runs no cases");
    for (function, words) in &commands {
        let package = words
            .windows(2)
            .find(|window| window[0] == "-p")
            .map(|window| window[1].as_str())
            .unwrap_or_else(|| panic!("`{function}`: a command names no package"));
        let tests: Vec<&str> = words
            .windows(2)
            .filter(|window| window[0] == "--test")
            .map(|window| window[1].as_str())
            .collect();
        let target = if words.iter().any(|word| word == "--lib") {
            "--lib"
        } else {
            assert!(!tests.is_empty(), "`{function}`: {package} has no target");
            tests[0]
        };
        for test in &tests {
            let file = repository()
                .join("crates")
                .join(package)
                .join("tests")
                .join(format!("{test}.rs"));
            assert!(
                file.is_file(),
                "`{function}`: {package} has no test target {test}"
            );
        }
        if let Some(exact) = words.iter().position(|word| word == "--exact") {
            assert_eq!(
                tests.len().max(1),
                1,
                "`{function}`: named cases of more than one target"
            );
            let named: Vec<&str> = words[exact + 1..]
                .iter()
                .take_while(|word| !word.starts_with("--"))
                .map(String::as_str)
                .collect();
            assert!(!named.is_empty(), "`{function}`: --exact names no case");
            for (at, name) in named.iter().enumerate() {
                assert!(
                    !named[..at].contains(name),
                    "`{function}`: {name} is named twice"
                );
                let function_name = name.rsplit("::").next().expect("a name");
                let held = files_of_cases(package, target, name).iter().any(|file| {
                    fs::read_to_string(file)
                        .is_ok_and(|text| text.contains(&format!("fn {function_name}(")))
                });
                assert!(held, "`{function}`: {package} has no case {name}");
            }
        } else {
            let minimum = words
                .windows(2)
                .find(|window| window[0] == "--at-least")
                .and_then(|window| window[1].parse::<u32>().ok());
            assert!(
                minimum.is_some_and(|minimum| minimum > 0),
                "`{function}`: a command that runs a whole target holds no minimum count of passed cases: {}",
                words.join(" ")
            );
        }
    }
}

/// KR-REQ-04.21: the contract script holds each command to what its test programs report. A command
/// passes only when every test program reports passed cases and no failed one, and a command that
/// names several cases with `--exact` passes only when as many passed as it names, because cargo
/// exits 0 for a name that matches nothing. A failed test command does not stop the commands after
/// it, and the script then exits 1. A command that runs a whole target passes only when at least its
/// minimum passed. The upgrade suite reads test components that the repository does not hold, so the
/// script builds them first; the fake `cargo` fails that suite when they are absent. This runs the
/// script against a `cargo` that reports what each case asks of it.
#[test]
fn the_contract_script_fails_a_command_whose_cases_did_not_all_run_and_pass() {
    let tools = TempDir::new().expect("a directory");
    let cargo = tools.path().join("cargo");
    fs::write(
        &cargo,
        r#"#!/bin/sh
# A build builds, whatever the cases do.
if [ "$1" = build ]; then exit 0; fi
# The upgrade suite panics where the test component has not been built.
case " $* " in
  *" --test upgrade "*)
    if [ ! -e "$FAKE_COMPONENT" ]; then
      echo "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.0s"
      exit 101
    fi ;;
esac
named=0
seen=0
for word in "$@"; do
  if [ "$seen" = 1 ]; then
    case "$word" in
      --*) seen=2 ;;
      *) named=$((named + 1)) ;;
    esac
  elif [ "$word" = --exact ]; then
    seen=1
  fi
done
if [ "$named" -gt 0 ]; then count=$named; else count=500; fi
case "$FAKE_CARGO" in
  right) echo "test result: ok. $count passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s" ;;
  few)
    if [ "$named" -eq 0 ]; then count=1; fi
    echo "test result: ok. $count passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s" ;;
  none) echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.0s" ;;
  short)
    if [ "$named" -gt 1 ]; then count=$((named - 1)); fi
    echo "test result: ok. $count passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s" ;;
  failed) echo "test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s"; exit 101 ;;
  silent) ;;
esac
"#,
    )
    .expect("a cargo");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let path = format!(
        "{}:{}",
        tools.path().display(),
        std::env::var("PATH").expect("a PATH")
    );
    // The script runs from a copy beside a stand-in for the build of the test components, which
    // makes the file that the fake `cargo` looks for.
    let script = tools.path().join("contract-cases.sh");
    fs::copy(repository().join("scripts/contract-cases.sh"), &script)
        .expect("a copy of the script");
    fs::write(
        tools.path().join("build-plugin-fixtures.sh"),
        "#!/bin/sh\ntouch \"$FAKE_COMPONENT\"\n",
    )
    .expect("a stand-in for the component build");
    let component = tools.path().join("component");
    let run = |mode: &str, fake: &str| {
        let _ = fs::remove_file(&component);
        let output = Command::new("bash")
            .arg(&script)
            .arg(mode)
            .env("PATH", &path)
            .env("FAKE_CARGO", fake)
            .env("FAKE_COMPONENT", &component)
            .current_dir(repository())
            .output()
            .expect("bash runs");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    };

    assert_eq!(
        run("upgrade", "right").0,
        Some(0),
        "the upgrade suite ran before the test components it reads were built"
    );
    for mode in ["fast", "upgrade", "windows"] {
        assert_eq!(run(mode, "right").0, Some(0), "{mode}: every case passed");
        for fake in ["none", "failed", "silent"] {
            assert_eq!(run(mode, fake).0, Some(1), "{mode}: {fake} passed");
        }
    }
    assert_eq!(
        run("fast", "short").0,
        Some(1),
        "a command that names its cases passed with one of them not run"
    );
    for mode in ["fast", "upgrade"] {
        assert_eq!(
            run(mode, "few").0,
            Some(1),
            "a command that runs a whole target passed with fewer cases than its minimum"
        );
    }
    let (_, output) = run("fast", "failed");
    let commands = contract_commands(
        &fs::read_to_string(repository().join("scripts/contract-cases.sh")).expect("the script"),
    )
    .into_iter()
    .filter(|(function, _)| function == "fast")
    .count();
    assert_eq!(
        output.matches("\n== cargo test ").count()
            + usize::from(output.starts_with("== cargo test ")),
        commands,
        "a command that fails stops the commands after it"
    );
    assert_eq!(run("neither", "right").0, Some(2), "an unknown mode ran");
}

/// One leg of a job's matrix: its `part`, the `minutes` its Test step is limited to when the entry
/// has them, and the words of its `packages`.
struct Leg {
    part: String,
    minutes: Option<u32>,
    packages: Vec<String>,
}

/// The legs of a job's matrix, in the order they are written: each entry from its `- name:` line
/// to the line after it that stands further left than the entry's keys.
fn matrix_legs(job: &str) -> Vec<Leg> {
    let lines: Vec<&str> = job.lines().collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&index| {
            lines[index].starts_with("          - name:")
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.trim_start().starts_with("part:"))
        })
        .collect();
    starts
        .iter()
        .map(|&start| {
            let end = lines[start + 1..]
                .iter()
                .position(|line| {
                    !line.trim().is_empty() && line.len() - line.trim_start().len() < 12
                })
                .map_or(lines.len(), |offset| start + 1 + offset);
            let entry = lines[start..end].join("\n");
            let packages = entry
                .lines()
                .skip_while(|line| key_value(line).is_none_or(|(_, key, _)| key != "packages"))
                .skip(1)
                .take_while(|line| line.len() - line.trim_start().len() > 12)
                .flat_map(str::split_whitespace)
                .map(str::to_owned)
                .collect();
            Leg {
                part: value_at(&entry, 12, "part").expect("a leg names its part"),
                minutes: value_at(&entry, 12, "minutes").and_then(|value| value.parse().ok()),
                packages,
            }
        })
        .collect()
}

/// Whether a step runs on the leg `part`, read from the step's own `if`: a step with none runs on
/// every leg, and one with a condition holds it as `&&` of `!cancelled()`, `success()`,
/// `always()`, `matrix.part == '<part>'`,
/// `startsWith(matrix.part, '<prefix>')`, a push to `main` (`github.ref == 'refs/heads/main'`) and
/// a result of an earlier step (`steps.<id>.outcome == 'failure'`), which every leg may have, so it
/// counts; with or without the `${{ }}` around it. Any other condition is one this reading does not
/// hold, and fails, so that a step is never counted or left out by a guess.
fn runs_on_leg(step: &str, part: &str) -> bool {
    let Some(condition) = step_condition(step) else {
        return true;
    };
    let inner = condition
        .strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .unwrap_or(&condition);
    let atoms: Vec<bool> = inner
        .split("&&")
        .map(|atom| {
            if matches!(
                atom,
                "!cancelled()" | "success()" | "always()" | "github.ref=='refs/heads/main'"
            ) || atom.starts_with("steps.")
            {
                true
            } else if let Some(named) = atom
                .strip_prefix("matrix.part=='")
                .and_then(|rest| rest.strip_suffix('\''))
            {
                named == part
            } else if let Some(prefix) = atom
                .strip_prefix("startsWith(matrix.part,'")
                .and_then(|rest| rest.strip_suffix("')"))
            {
                part.starts_with(prefix)
            } else {
                panic!("a step's condition the case cannot read: {condition}")
            }
        })
        .collect();
    atoms.iter().all(|runs| *runs)
}

/// The minutes a job keeps over its steps' limits for the set-up and clean-up that no step limit
/// counts.
const SET_UP_AND_CLEAN_UP_MINUTES: u32 = 3;

/// The minutes at which GitHub ends a hosted job that has no limit of its own.
const HOSTED_JOB_MINUTES: u32 = 360;

/// The limit a step gives itself, in minutes, if it has one: its `timeout-minutes`, which on a test
/// leg is the `minutes` of the leg's entry.
fn step_limit(step: &str, leg: Option<&Leg>) -> Option<u32> {
    let limit = value_at(step, 8, "timeout-minutes")?;
    if compact(&limit) == "${{matrix.minutes}}" {
        let leg = leg.unwrap_or_else(|| {
            panic!("a step takes its limit from a matrix its job has not:\n{step}")
        });
        Some(
            leg.minutes
                .unwrap_or_else(|| panic!("the {} leg has no minutes", leg.part)),
        )
    } else {
        Some(
            limit
                .parse()
                .unwrap_or_else(|_| panic!("a step's limit that is no number: {limit}")),
        )
    }
}

/// The macOS job of the landing workflow runs each leg of its matrix on a runner of its own, and a
/// leg runs the steps that apply to its `part`. A leg whose steps' limits add up to more than the
/// job's limit can have the job end in the middle of a later step, or before its evidence upload,
/// although every step stayed inside its own limit. So each leg's steps' limits, with 3 minutes
/// over for the set-up and clean-up that no step limit counts, fit in the job's limit, which is
/// under the 360 minutes at which GitHub ends a hosted job; a test leg's Test step takes its limit
/// from the `minutes` of its entry.
#[test]
fn every_leg_of_the_landing_workflows_macos_job_has_step_limits_that_fit_in_the_jobs_limit() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let text = job(&workflow, "macos");
    let job_limit = value_at(&header(&text), 4, "timeout-minutes")
        .and_then(|value| value.parse::<u32>().ok())
        .expect("the macOS job has a limit of its own");
    assert!(
        job_limit < 360,
        "the macOS job's limit of {job_limit} minutes is not under the 360 GitHub ends a hosted job at"
    );
    let matrix = matrix_legs(&text);
    assert_eq!(
        matrix
            .iter()
            .map(|leg| leg.part.clone())
            .collect::<Vec<_>>(),
        legs(&text),
        "the macOS job's matrix is not read as the legs it names"
    );
    assert_eq!(
        sorted_macos_parts(&text),
        MACOS_PARTS,
        "the macOS job's matrix is not the four entries it is meant to have, each once"
    );
    for leg in &matrix {
        let total: u32 = steps_of(&text)
            .iter()
            .filter(|step| runs_on_leg(step, &leg.part))
            .map(|step| {
                step_limit(step, Some(leg))
                    .unwrap_or_else(|| panic!("a step of the macOS job has no limit:\n{step}"))
            })
            .sum();
        assert!(
            total + SET_UP_AND_CLEAN_UP_MINUTES <= job_limit,
            "the {} leg of the macOS job has steps whose limits add up to {total} minutes, which with the \
             {SET_UP_AND_CLEAN_UP_MINUTES} for the set-up and clean-up pass the job's {job_limit}",
            leg.part
        );
    }
}

/// The workflows that the gate runs and whose steps carry limits of their own: the landing workflow
/// and the conformance workflow. The other workflows' steps have none, except the baseline floors'
/// few, which sit far under their jobs'.
const WORKFLOWS_WITH_STEP_LIMITS: [&str; 2] = ["core-ci.yml", "conformance.yml"];

/// A job that stops at its own limit ends in the middle of a later step, or before its evidence
/// upload, when the limits of its steps add up to more than it, although every step stayed inside
/// its own. So in every job of these workflows, and on every leg of one that names its legs, the
/// explicit limits of the steps that run, with the same 3 minutes over for the set-up and clean-up
/// as the macOS legs have, fit in the job's limit; a job with none has the 360 minutes at which
/// GitHub ends a hosted job. A step with no limit adds nothing, and a job whose matrix names no
/// `part` counts every step it has.
#[test]
fn every_job_of_the_workflows_the_gate_runs_has_step_limits_that_fit_in_the_jobs_limit() {
    let mut seen = Vec::new();
    let mut misses = Vec::new();
    for file in WORKFLOWS_WITH_STEP_LIMITS {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(file))
            .expect("a workflow");
        for name in job_names(&workflow) {
            let text = job(&workflow, &name);
            let job_limit = value_at(&header(&text), 4, "timeout-minutes").map_or(
                HOSTED_JOB_MINUTES,
                |value| {
                    value
                        .parse::<u32>()
                        .unwrap_or_else(|_| panic!("the {name} job's limit is no number: {value}"))
                },
            );
            assert!(
                job_limit <= HOSTED_JOB_MINUTES,
                "the {name} job's limit of {job_limit} minutes is over the {HOSTED_JOB_MINUTES} GitHub ends a hosted job at"
            );
            let steps = steps_of(&text);
            let matrix = matrix_legs(&text);
            let totals: Vec<(String, u32)> = if matrix.is_empty() {
                vec![(
                    name.clone(),
                    steps.iter().filter_map(|step| step_limit(step, None)).sum(),
                )]
            } else {
                matrix
                    .iter()
                    .map(|leg| {
                        let total = steps
                            .iter()
                            .filter(|step| runs_on_leg(step, &leg.part))
                            .filter_map(|step| step_limit(step, Some(leg)))
                            .sum();
                        (format!("{name} ({} leg)", leg.part), total)
                    })
                    .collect()
            };
            for (label, total) in totals {
                if total + SET_UP_AND_CLEAN_UP_MINUTES > job_limit {
                    misses.push(format!(
                        "{file}: the {label} job has steps whose limits add up to {total} minutes, which with the \
                         {SET_UP_AND_CLEAN_UP_MINUTES} for the set-up and clean-up pass the job's {job_limit}"
                    ));
                }
            }
            seen.push(name);
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
    // A reading that finds no jobs would pass for every job: the jobs that must be read are named.
    for name in [
        "rust",
        "rust-tests",
        "shipped-hold",
        "contract-tests",
        "android-app",
        "ios",
        "macos",
        "macos-shipped-hold",
        "macos-reference",
        "linux",
        "windows",
    ] {
        assert!(
            seen.iter().any(|read| read == name),
            "the {name} job was not read"
        );
    }
}

/// The number that starts `text`, if it starts with digits.
fn leading_number(text: &str) -> Option<u32> {
    text.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// The seconds of waiting that the lines of a step declare in the two forms this reading knows: a
/// loop that gives up when `SECONDS - <start>` passes a number (`-gt 600`), and a `sleep` on a line
/// of its own. Any other wait is not read.
fn waits_in_lines(text: &str) -> u32 {
    text.lines()
        .map(|line| {
            let line = without_comment(line).trim();
            if let Some(seconds) = line.strip_prefix("sleep ") {
                return leading_number(seconds.trim()).unwrap_or(0);
            }
            line.split_once("SECONDS - ")
                .and_then(|(_, after)| after.split_once(" -gt "))
                .and_then(|(_, number)| leading_number(number))
                .unwrap_or(0)
        })
        .sum()
}

/// The seconds a script declares that it may wait, in the forms this reading knows: its deadline
/// (`deadline="${NAME:-240}"`) once for each `wait_for` call and once for each factor of a
/// `$((deadline * 4))`, and a deadline it counts from its own start (`deadline=$((SECONDS + 300))`).
/// A script that declares none gives 0.
fn waits_in_script(script: &str) -> u32 {
    let deadline = script.lines().find_map(|line| {
        let value = line.trim().strip_prefix("deadline=\"${")?;
        leading_number(value.split_once(":-")?.1)
    });
    let counted = deadline.map_or(0, |deadline| {
        let calls = script
            .lines()
            .filter(|line| line.trim_start().starts_with("wait_for \""))
            .count();
        let factors: u32 = script
            .match_indices("$((deadline * ")
            .filter_map(|(at, marker)| leading_number(&script[at + marker.len()..]))
            .sum();
        deadline * (u32::try_from(calls).expect("a few calls") + factors)
    });
    let from_start: u32 = script
        .lines()
        .filter_map(|line| leading_number(line.trim().strip_prefix("deadline=$((SECONDS + ")?))
        .sum();
    counted + from_start
}

/// The scripts under `scripts/` that a step names, each once.
fn scripts_named_by(step: &str) -> Vec<String> {
    let mut names: Vec<String> = step
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'', '(', ')', ';']))
        .filter(|word| word.starts_with("scripts/") && word.ends_with(".sh"))
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The seconds of waiting a step declares: its own lines' and those of each script it names.
fn declared_waits(step: &str) -> u32 {
    waits_in_lines(step)
        + scripts_named_by(step)
            .iter()
            .map(|name| {
                waits_in_script(&fs::read_to_string(repository().join(name)).unwrap_or_default())
            })
            .sum::<u32>()
}

/// The scripts whose waits this reading must find, so that a reading that finds none, because a
/// script changed the way it states its deadline, is not taken for a step with nothing to wait for.
const SCRIPTS_THAT_WAIT: [&str; 4] = [
    "scripts/android-app-launch.sh",
    "scripts/ios-app-launch.sh",
    "scripts/free-simulator-runtimes.sh",
    "scripts/desktop-controls-macos.sh",
];

/// A step that waits for a device, a boot or a window and gives up with an error line of its own,
/// and keeps the device's log after it, can only do that if its limit lets it reach the end of its
/// waits: a step that GitHub ends first has no error line and no log. So the limit of every step of
/// these workflows that has one is more than the seconds of waiting that the step and the scripts it
/// names declare, where this reading can read them.
#[test]
fn every_step_with_a_limit_has_more_time_than_the_waits_it_and_its_scripts_declare() {
    for script in SCRIPTS_THAT_WAIT {
        let text = fs::read_to_string(repository().join(script)).expect("a script");
        assert!(waits_in_script(&text) > 0, "no wait is read in {script}");
    }
    let mut misses = Vec::new();
    for file in WORKFLOWS_WITH_STEP_LIMITS {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(file))
            .expect("a workflow");
        for name in job_names(&workflow) {
            for step in steps_of(&job(&workflow, &name)) {
                let Some(limit) = value_at(&step, 8, "timeout-minutes")
                    .and_then(|value| value.parse::<u32>().ok())
                else {
                    continue;
                };
                let waits = declared_waits(&step);
                if waits >= limit * 60 {
                    misses.push(format!(
                        "{file}: the step \"{}\" of the {name} job has {limit} minutes, which is not more than the {waits} seconds of waiting that it and its scripts declare",
                        value_at(&step, 8, "name").unwrap_or_default()
                    ));
                }
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// The jobs whose every step has a limit of its own: a step that hangs is ended by it, and the
/// evidence upload after it still has its own time.
const JOBS_WITH_A_LIMIT_ON_EVERY_STEP: [&str; 2] = ["android-app", "ios"];

#[test]
fn every_step_of_the_android_and_ios_jobs_has_a_limit_of_its_own() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let mut misses = Vec::new();
    for name in JOBS_WITH_A_LIMIT_ON_EVERY_STEP {
        let steps = steps_of(&job(&workflow, name));
        assert!(steps.len() >= 10, "the {name} job's steps were not read");
        for step in steps {
            if value_at(&step, 8, "timeout-minutes").is_none() {
                misses.push(format!(
                    "the step \"{}\" of the {name} job has no limit",
                    value_at(&step, 8, "name").unwrap_or_default()
                ));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// The android job runs the Kotlin unit tests of the phone's application, which need no device, on
/// the JDK that its builds use. The step runs whatever the builds did, so that each answer is read
/// on its own, has a limit of its own, and writes the JUnit files under the evidence directory,
/// before the step that uploads that directory.
#[test]
fn the_android_job_runs_the_applications_unit_tests_and_keeps_their_results() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let android = job(&workflow, "android-app");
    let running: Vec<String> = steps_of(&android)
        .into_iter()
        .filter(|step| {
            step.lines()
                .any(|line| starts(line, "scripts/android-unit-tests.sh"))
        })
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the android job runs the unit tests in {} steps, not one",
        running.len()
    );
    let step = &running[0];
    assert!(!is_disabled(step), "the unit tests' step is disabled");
    assert_eq!(
        step_condition(step),
        Some(compact("${{ !cancelled() }}")),
        "the unit tests' step does not run whatever the builds before it did"
    );
    assert!(
        value_at(step, 8, "timeout-minutes").is_some(),
        "the unit tests' step has no limit"
    );
    assert!(
        step.contains("scripts/lib/artifacts-dir.sh")
            && step.contains("--results=\"$kr_artifacts/"),
        "the unit tests' results are not written under the evidence directory:\n{step}"
    );
    let ran = position_of_tool(&android, "scripts/android-unit-tests.sh")
        .expect("the unit tests' step stands in the job");
    let kept = position_of_id(&android, "keep-the-android-evidence")
        .expect("the android job's evidence upload has its id");
    assert!(
        ran < kept,
        "the unit tests' step stands after the step that uploads the evidence"
    );
}

/// The ios job runs the unit tests of the Swift package that holds the application's session, call
/// link and QR reading code, on the runner's own macOS with no simulator. The step runs whatever
/// the steps before it did, so that each answer is read on its own, has a limit of its own, and
/// writes the result tree under the evidence directory, before the step that uploads that directory.
#[test]
fn the_ios_job_runs_the_session_packages_unit_tests_and_keeps_their_results() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let ios = job(&workflow, "ios");
    let running: Vec<String> = steps_of(&ios)
        .into_iter()
        .filter(|step| {
            step.lines()
                .any(|line| starts(line, "scripts/ios-session-tests.sh"))
        })
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the ios job runs the package's unit tests in {} steps, not one",
        running.len()
    );
    let step = &running[0];
    assert!(
        !is_disabled(step),
        "the package's unit tests' step is disabled"
    );
    assert_eq!(
        step_condition(step),
        Some(compact("${{ !cancelled() }}")),
        "the package's unit tests' step does not run whatever the steps before it did"
    );
    assert!(
        value_at(step, 8, "timeout-minutes").is_some(),
        "the package's unit tests' step has no limit"
    );
    assert!(
        step.contains("scripts/lib/artifacts-dir.sh")
            && step.contains("--results=\"$kr_artifacts/"),
        "the package's unit tests' results are not written under the evidence directory:\n{step}"
    );
    let ran = position_of_tool(&ios, "scripts/ios-session-tests.sh")
        .expect("the package's unit tests' step stands in the job");
    let kept = position_of_id(&ios, "keep-the-ios-evidence")
        .expect("the ios job's evidence upload has its id");
    assert!(
        ran < kept,
        "the package's unit tests' step stands after the step that uploads the evidence"
    );
}

/// The shell-packages job builds the zsh, bash and fish packages, and then runs the release tool's
/// cases over them: an ordinary run has no package, so it leaves out the cases that build a tree
/// of this checkout's packages, sign it and check it. The step runs the manual workflow's own
/// command, whole, so that the plan's entry for those cases names a line the gate runs. It stands
/// after every step that builds a package, runs whenever the steps before it passed, and has a
/// limit of its own. The job waits for no other job, which could leave it skipped. The step has no
/// key but its name, its limit and its run block, and that block is the command alone, so that no
/// line around it, folded block, shell or environment changes what runs.
#[test]
fn the_shell_packages_job_runs_the_release_trees_ignored_cases_after_it_builds_the_packages() {
    const COMMAND: &str =
        "cargo test --locked -p kr-release --test release_tree -- --include-ignored";
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let packages = job(&workflow, "shell-packages");
    let head = header(&packages);
    assert!(!is_disabled(&head), "the shell-packages job is disabled");
    assert_eq!(
        job_condition(&packages),
        None,
        "the shell-packages job has a condition of its own"
    );
    assert!(
        value_at(&head, 4, "needs").is_none() && !head.contains("\n    needs:"),
        "the shell-packages job waits for another job, which can leave it skipped"
    );
    let steps = steps_of(&packages);
    let running: Vec<usize> = (0..steps.len())
        .filter(|&at| steps[at].lines().any(|line| line.trim() == COMMAND))
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the shell-packages job has {} steps with the line `{COMMAND}`, not one",
        running.len()
    );
    let ran = running[0];
    let step = &steps[ran];
    assert!(
        !is_disabled(step),
        "the step that runs the release tree's cases is disabled"
    );
    assert_eq!(
        step_condition(step),
        None,
        "the step that runs the release tree's cases has a condition of its own, and does not run whenever the steps before it passed"
    );
    assert!(
        value_at(step, 8, "timeout-minutes").is_some(),
        "the step that runs the release tree's cases has no limit"
    );
    assert_eq!(
        commands_of(step),
        Some(vec![COMMAND]),
        "the step that runs the release tree's cases has a run block that is not the command alone in a literal block: a line before or after it, control flow around it or a folded block changes what runs"
    );
    let keys: Vec<String> = step
        .lines()
        .filter_map(key_value)
        .filter(|(indent, ..)| *indent == 8)
        .map(|(_, key, _)| key)
        .collect();
    assert_eq!(
        keys,
        ["name", "timeout-minutes", "run"],
        "the step that runs the release tree's cases has keys other than its name, its limit and its run block: a shell, an environment, a directory or an action changes what runs"
    );
    let built = steps.iter().rposition(|step| {
        step.lines()
            .any(|line| starts(line, "scripts/build-shells.sh"))
    });
    assert!(
        built.is_some_and(|built| built < ran),
        "the step that runs the release tree's cases stands at {ran}, and a step that builds the packages stands at {built:?}: the cases run before the packages are built"
    );
}

/// The names of the jobs of a workflow, in the order they are written.
fn job_names(workflow: &str) -> Vec<String> {
    let mut in_jobs = false;
    let mut names = Vec::new();
    for line in workflow.lines() {
        if line == "jobs:" {
            in_jobs = true;
        } else if in_jobs
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && !line.trim_start().starts_with('#')
            && without_comment(line).ends_with(':')
        {
            names.push(
                without_comment(line)
                    .trim()
                    .trim_end_matches(':')
                    .to_owned(),
            );
        }
    }
    names
}

/// The scripts a macOS job runs that start a daemon and sessions, besides every `cargo test`.
const SCRIPTS_THAT_START_A_DAEMON: [&str; 2] = ["scripts/end-to-end.sh", "scripts/performance.sh"];

/// Whether `line` runs `cargo test`, with or without a toolchain selector (`cargo +stable test`), at
/// the start of the line or inside a command substitution or an assignment.
fn runs_cargo_test(line: &str) -> bool {
    line.match_indices("cargo").any(|(at, word)| {
        let mut words = line[at + word.len()..].split_whitespace();
        let command = match words.next() {
            Some(first) if first.starts_with('+') => words.next(),
            first => first,
        };
        line[at + word.len()..].starts_with(char::is_whitespace)
            && command.is_some_and(|command| {
                command.strip_prefix("test").is_some_and(|rest| {
                    !rest.starts_with(|next: char| {
                        next.is_alphanumeric() || next == '-' || next == '_'
                    })
                })
            })
    })
}

/// The jobs of `workflow` that can run on macOS and run tests: the runner is a macOS one, or
/// `matrix.` something while the job's own matrix names a macOS one, and a step runs `cargo test` in
/// any form (a package, a target, a filter, one inside a command substitution) or one of
/// [`SCRIPTS_THAT_START_A_DAEMON`].
fn macos_jobs_that_run_tests(workflow: &str) -> Vec<String> {
    job_names(workflow)
        .into_iter()
        .filter(|name| {
            let text = job(workflow, name);
            let head = header(&text);
            let on_macos = head.lines().any(|line| {
                let line = line.trim();
                line.starts_with("runs-on:")
                    && (line.contains("macos")
                        || (line.contains("matrix.") && head.contains("macos")))
            });
            on_macos
                && steps_of(&text).iter().any(|step| {
                    step.lines().any(|line| {
                        runs_cargo_test(without_comment(line))
                            || SCRIPTS_THAT_START_A_DAEMON
                                .iter()
                                .any(|tool| starts(line, tool))
                    })
                })
        })
        .collect()
}

/// Whether job `name` of `workflow` sets the opt-in for the whole job, in its own `env` map, so that
/// every step that runs tests has it.
fn asks_for_the_accounts_launchd(workflow: &str, name: &str) -> bool {
    job_environment(&job(workflow, name))
        .iter()
        .any(|line| line == "KR_ALLOW_ACCOUNT_LAUNCHD: \"1\"")
}

/// The tests that start a daemon through the user's service manager load jobs into the account's
/// own launchd on macOS, and stand down, or run detached, in a run that does not set
/// `KR_ALLOW_ACCOUNT_LAUNCHD`, as a person's own Mac does. Every job of the landing workflow that can
/// run on macOS and runs a `cargo test` in any form, the end-to-end demonstrations or the
/// performance measurements, a matrix leg among them, sets it for the whole job, and so does the
/// macOS job of the conformance workflow, so that those runs happen on the runner whose account is
/// for the run alone and are not reported as passed without having run.
#[test]
fn the_macos_runs_of_the_workspace_tests_ask_for_the_accounts_launchd() {
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let running = macos_jobs_that_run_tests(&landing);
    // A selection that finds nothing would pass for every job: the jobs that exist are named.
    for name in [
        "macos",
        "macos-reference",
        "macos-powershell",
        "macos-shell-packages",
        "companion",
    ] {
        assert!(
            running.iter().any(|found| found == name),
            "the {name} job of the landing workflow is no macOS job that runs tests; found {running:?}"
        );
    }
    for name in &running {
        assert!(
            asks_for_the_accounts_launchd(&landing, name),
            "the {name} job of the landing workflow runs tests on macOS and does not ask for the \
             account's own launchd in its own environment"
        );
    }
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    // In the job's own `env` map, so that every step that runs tests has it.
    assert!(
        asks_for_the_accounts_launchd(&report, "macos"),
        "the macOS job of the conformance workflow does not ask for the account's own launchd in \
         its own environment"
    );
}

/// The selection finds a macOS job in each form it can take, and no other job, and the job that
/// does not set the opt-in is the one the check names.
#[test]
fn the_macos_selection_finds_every_form_of_a_test_run_and_the_job_that_does_not_ask() {
    let workflow = |strategy: &str, runs_on: &str, env: &str, step: &str| {
        format!(
            "jobs:\n  a:\n    name: a\n{strategy}    runs-on: {runs_on}\n{env}    steps:\n      - name: t\n        run: {step}\n"
        )
    };
    let ask = "    env:\n      KR_ALLOW_ACCOUNT_LAUNCHD: \"1\"\n";
    let matrix = "    strategy:\n      matrix:\n        os: [ubuntu-24.04, macos-15]\n";
    for step in [
        "cargo test --locked -p kr-cli",
        "cargo test --locked --workspace",
        "cases=\"$(cargo test --locked -p x -- --list)\"",
        "KR_CASE=\"$id\" cargo test --locked -p x --test y",
        "cargo +stable test --locked -p kr-cli",
        "cases=\"$(cargo +1.90.0 test --locked -p x -- --list)\"",
        "bash scripts/end-to-end.sh",
        "bash scripts/performance.sh",
    ] {
        let missing = workflow("", "macos-15", "", step);
        assert_eq!(macos_jobs_that_run_tests(&missing), ["a"], "{step}");
        assert!(!asks_for_the_accounts_launchd(&missing, "a"), "{step}");
        let asking = workflow("", "macos-15", ask, step);
        assert_eq!(macos_jobs_that_run_tests(&asking), ["a"], "{step}");
        assert!(asks_for_the_accounts_launchd(&asking, "a"), "{step}");
    }
    // A matrix leg: the runner is the matrix's, and the matrix names a macOS one.
    let leg = workflow(
        matrix,
        "${{ matrix.os }}",
        "",
        "cargo test --locked -p kr-client",
    );
    assert_eq!(macos_jobs_that_run_tests(&leg), ["a"]);
    assert!(!asks_for_the_accounts_launchd(&leg, "a"));
    // No other job is selected: a Linux runner, a matrix with no macOS leg, a macOS job that only
    // builds, and a step that names the command only in a comment.
    for other in [
        workflow("", "ubuntu-24.04", "", "cargo test --locked -p x"),
        workflow(
            "    strategy:\n      matrix:\n        os: [ubuntu-24.04]\n",
            "${{ matrix.os }}",
            "",
            "cargo test --locked -p x",
        ),
        workflow("", "macos-15", "", "cargo build --locked --workspace"),
        workflow(
            "",
            "macos-15",
            "",
            "cargo +stable build --locked --workspace",
        ),
        workflow("", "macos-15", "", "echo done # cargo test is not run here"),
        workflow(
            "",
            "macos-15",
            "",
            "echo done # cargo +stable test is not run here",
        ),
    ] {
        assert!(macos_jobs_that_run_tests(&other).is_empty(), "{other}");
    }
}

/// The reference host's job builds the release profile in hours when its cargo cache is gone, and a
/// run that ends without saving the cache starts cold again. So the save runs after a good build
/// whatever a later step does (a failure, a limit, a cancelled run) and after no build that did not
/// end well: it is the job's one save, its condition reads the outcome of the step that builds and
/// of no other, and it comes after the measurements and the whole-reconnect case, because the save
/// takes the workspace's own output out of the build directory and they run that output.
#[test]
fn the_reference_host_job_saves_its_cargo_cache_after_a_good_build_whatever_follows() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let text = job(&workflow, "macos-reference");
    // Every step that saves a cache, by the shared action or by the cache action itself.
    let saves: Vec<String> = steps_of(&text)
        .into_iter()
        .filter(|step| step.contains("cache-save") || step.contains("cache/save"))
        .collect();
    assert_eq!(saves.len(), 1, "the job does not save a cache once");
    let save = &saves[0];
    assert!(
        save.contains("uses: ./.github/actions/cargo-cache-save"),
        "the job's save is not the shared action's"
    );
    assert!(!is_disabled(save), "the save step is disabled");
    let condition = step_condition(save)
        .expect("the save step has no condition, so a failed step before it ends the job unsaved");
    // `always()` is the one status function: `success()` or `failure()` beside it would end the
    // save after a failed step or after a good one, and `cancelled()` would end it in a cancelled
    // run, which a newer push makes.
    assert!(
        condition.contains("always()")
            && !condition.contains("||")
            && ["success()", "failure()", "cancelled()"]
                .iter()
                .all(|other| !condition.contains(other)),
        "the save step's condition does not hold after a failed or cut step and after nothing else"
    );
    let named = steps_named(&condition);
    assert_eq!(
        named.len(),
        1,
        "the save step's condition does not read the outcome of one step, the build"
    );
    let build_at = position_of_id(&text, &named[0])
        .unwrap_or_else(|| panic!("no step of the job has the id {}", named[0]));
    assert_eq!(
        Some(build_at),
        position_of_tool(&text, "cargo build"),
        "the step whose outcome the save reads is not the step that builds"
    );
    assert!(
        condition.contains(&format!("steps.{}.outcome=='success'", named[0])),
        "the save step does not require the build to have ended well"
    );
    let measure_at = position_of_tool(&text, "scripts/performance.sh")
        .expect("a step of the job runs the measurements");
    let save_at = steps_of(&text)
        .iter()
        .position(|step| step == save)
        .expect("the save is a step of the job");
    assert!(
        build_at < measure_at && measure_at < save_at,
        "the save does not come after the build and the measurements: it would take out the \
         output the measurements run"
    );
    // The whole-reconnect case runs the release build the job made, so it runs before the save,
    // and it fails the step when its output does not say that the target was asserted.
    let reconnect: Vec<String> = steps_holding(&text, "--test network_reconnect_time")
        .into_iter()
        .filter(|step| !step.contains("--no-run"))
        .collect();
    assert_eq!(
        reconnect.len(),
        1,
        "the job does not run the whole-reconnect case in one step"
    );
    assert!(
        reconnect[0].contains("cargo test --locked --release -p kr-controller"),
        "the whole-reconnect case does not run in the release build"
    );
    assert!(
        reconnect[0].contains("grep -q -F 'no measured shortfall, so the target is asserted here'")
            && reconnect[0].contains("exit 1"),
        "the whole-reconnect step does not fail when the case asserted nothing"
    );
    let reconnect_at = steps_of(&text)
        .iter()
        .position(|step| step == &reconnect[0])
        .expect("the whole-reconnect step is a step of the job");
    assert!(
        build_at < reconnect_at && reconnect_at < save_at,
        "the whole-reconnect step does not run after the build and before the save"
    );
}

/// What a cold build of the reference host's job needs: its runner took 120 minutes for the first
/// of the build step's three commands, so the step has at least twice that. Every step has a limit of
/// its own, the limits add up to less than the job's, and the job's is under the 360 minutes at which
/// GitHub ends a hosted job, so that a step is ended by its own limit and the steps after it still
/// report.
#[test]
fn the_reference_host_job_limits_give_a_cold_build_its_time_and_fit_inside_githubs() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let text = job(&workflow, "macos-reference");
    let minutes = |text: &str, indent: usize| {
        value_at(text, indent, "timeout-minutes").and_then(|value| value.parse::<u32>().ok())
    };
    let job_limit = minutes(&header(&text), 4).expect("the job has no limit of its own");
    let steps = steps_of(&text);
    let mut total = 0;
    for step in &steps {
        total +=
            minutes(step, 8).unwrap_or_else(|| panic!("a step has no limit of its own:\n{step}"));
    }
    let build = &steps_running(&text, "cargo build")[0];
    assert!(
        minutes(build, 8).is_some_and(|limit| limit >= 240),
        "the build step has less than twice what a cold build's first command took on this runner"
    );
    assert!(
        total < job_limit,
        "the steps' limits add up to {total} minutes, which the job's {job_limit} does not exceed"
    );
    assert!(
        job_limit < 360,
        "the job's limit of {job_limit} minutes is not under the 360 GitHub ends a hosted job at"
    );
}

/// The names of a workflow's jobs, in file order: the keys at two spaces in the `jobs:` block, which
/// ends at the next line at the left margin. A key there that is not a name and a colon alone (an
/// anchor or a mapping on the same line) is a layout this file's reading does not hold, and fails.
fn jobs_of(workflow: &str) -> Vec<String> {
    workflow
        .lines()
        .skip_while(|line| without_comment(line) != "jobs:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with([' ', '#']))
        .map(without_comment)
        .filter(|line| {
            line.starts_with("  ") && !line.starts_with("   ") && !line.trim().is_empty()
        })
        .filter(|line| !line.trim_start().starts_with('#'))
        .map(|line| {
            line.strip_prefix("  ")
                .and_then(|key| key.strip_suffix(':'))
                .unwrap_or_else(|| panic!("a job header the case cannot read: {line:?}"))
                .to_owned()
        })
        .collect()
}

/// A step of the plan builds the report's own package again, and Windows does not let the program
/// that is running be replaced, so the report never runs from the file the build wrote. No job of
/// the conformance workflow starts it with `cargo run`, and the Windows job runs a copy of it.
#[test]
fn no_job_of_the_conformance_workflow_runs_the_report_from_the_file_the_build_wrote() {
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    for line in report
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        assert!(
            !(line.contains("cargo run") && line.contains("kr-conformance")),
            "the conformance workflow starts the report with cargo run: {line}"
        );
    }
    let starting = steps_holding(&job(&report, "windows"), "kr-conformance.exe");
    assert!(
        starting.iter().all(|step| step.contains("Copy-Item")),
        "the Windows job runs the report's program without copying it first"
    );
}

/// The Linux job of the conformance workflow runs its platform's plan in two parts and the macOS job
/// in three, one in each leg of the job's matrix: the workspace's tests took 177 minutes of the
/// Linux job's 240-minute report step in the run of 21 November, so that the step ended before its
/// last three steps, and a hosted macOS volume that is held for more than three hours loses files.
/// Each leg's report takes its own part, and each part keeps its evidence under a name of its own,
/// so that one part's upload does not meet another's.
#[test]
fn the_linux_job_of_the_conformance_workflow_runs_its_plan_in_two_parts_and_the_macos_job_in_three()
{
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    for (name, parts) in [("linux", 2_u32), ("macos", 3)] {
        let text = job(&report, name);
        let legs: Vec<String> = (1..=parts).map(|part| part.to_string()).collect();
        assert!(
            text.contains(&format!("part: [{}]", legs.join(", "))),
            "the {name} job's matrix does not have its {parts} parts"
        );
        let runs = steps_holding(&text, "bash scripts/run-conformance.sh");
        assert_eq!(
            runs.len(),
            1,
            "the {name} job starts the report in {} steps",
            runs.len()
        );
        assert!(
            runs[0].contains("REPORT_PART: ${{ matrix.part }}")
                && runs[0].contains(&format!("--part \"$REPORT_PART/{parts}\"")),
            "the {name} job's report does not take the part its leg names: {}",
            runs[0]
        );
        let uploads = steps_holding(
            &text,
            &format!("name: conformance-{name}-part-${{{{ matrix.part }}}}"),
        );
        assert_eq!(
            uploads.len(),
            2,
            "the {name} job's two tries to keep its evidence do not both name the part"
        );
    }
}

/// Every job of the conformance workflow has a limit of its own, under the 360 minutes at which
/// GitHub ends a hosted job, and each job's steps have limits that add up to less than it, with
/// 3 minutes over for the set-up and clean-up that no step limit counts. So a step that hangs is
/// ended by its own limit, the steps after it still report, and the evidence upload and its second
/// try, which are among the steps counted, keep their own time when every step before them has used
/// its whole limit.
#[test]
fn every_job_of_the_conformance_workflow_has_a_limit_under_githubs_and_its_steps_limits_fit_in_it()
{
    let workflow = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let jobs = jobs_of(&workflow);
    assert!(
        ["linux", "macos", "windows"]
            .iter()
            .all(|name| jobs.iter().any(|job| job == name)),
        "the workflow's jobs: {jobs:?}"
    );
    let minutes = |text: &str, indent: usize| {
        value_at(text, indent, "timeout-minutes").and_then(|value| value.parse::<u32>().ok())
    };
    for name in &jobs {
        let text = job(&workflow, name);
        let limit = minutes(&header(&text), 4)
            .unwrap_or_else(|| panic!("the {name} job has no limit of its own"));
        assert!(
            limit < 360,
            "the {name} job's limit of {limit} minutes is not under the 360 GitHub ends a hosted job at"
        );
        let total: u32 = steps_of(&text)
            .iter()
            .map(|step| {
                minutes(step, 8)
                    .unwrap_or_else(|| panic!("a step of the {name} job has no limit:\n{step}"))
            })
            .sum();
        assert!(
            total + SET_UP_AND_CLEAN_UP_MINUTES <= limit,
            "the {name} job's steps' limits add up to {total} minutes, which with the \
             {SET_UP_AND_CLEAN_UP_MINUTES} for the set-up and clean-up reach its {limit}"
        );
    }
}

/// A person on Windows is shown the PowerShell commands that start the report twice: in the guide,
/// and in what the script prints where it refuses to run there. They are the same lines.
#[test]
fn the_guides_powershell_block_is_what_the_script_prints_on_windows() {
    let guide = fs::read_to_string(repository().join("docs/conformance/README.md"))
        .expect("the conformance guide");
    let block: Vec<&str> = guide
        .lines()
        .skip_while(|line| *line != "```powershell")
        .skip(1)
        .take_while(|line| *line != "```")
        .collect();
    assert!(!block.is_empty(), "the guide holds no PowerShell block");
    let script = fs::read_to_string(repository().join("scripts/run-conformance.sh"))
        .expect("the conformance script");
    // The lines after the one that says to start the report from PowerShell, up to the script's
    // exit: each is an `echo` of the line, two spaces in, to the error output.
    let printed: Vec<String> = script
        .lines()
        .skip_while(|line| !line.contains("start the report from PowerShell"))
        .skip(1)
        .take_while(|line| line.trim() != "exit 2")
        .map(|line| {
            let echoed = line
                .trim()
                .strip_prefix("echo ")
                .and_then(|rest| rest.strip_suffix(" >&2"))
                .unwrap_or_else(|| panic!("not an echo to the error output: {line}"));
            let quoted = &echoed[1..echoed.len() - 1];
            quoted
                .strip_prefix("  ")
                .unwrap_or_else(|| panic!("not two spaces in: {line}"))
                .to_owned()
        })
        .collect();
    assert_eq!(
        printed, block,
        "the script prints other commands than the guide shows for Windows"
    );
}

/// The report builds every suite's test programs in turn into one directory, with no build cache,
/// and the debug information is the greater part of what that directory holds. A run of the
/// Windows job that built with it filled the drive near the end, and the last two suites failed to
/// build. Each job of the conformance workflow, like the landing workflow, builds without it.
#[test]
fn every_job_of_the_conformance_workflow_builds_without_debug_information() {
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let names = jobs_of(&report);
    assert!(!names.is_empty(), "the conformance workflow has no job");
    for name in &names {
        // In the job's own `env` map, so that every step that builds has it.
        let environment = job_environment(&job(&report, name));
        for variable in [
            "CARGO_PROFILE_DEV_DEBUG: \"0\"",
            "CARGO_PROFILE_TEST_DEBUG: \"0\"",
        ] {
            assert!(
                environment.iter().any(|line| line == variable),
                "the {name} job of the conformance workflow does not set {variable} in its own \
                 environment"
            );
        }
    }
}

/// The conformance workflow's Linux job builds the test programs of every suite into one target
/// directory, and the symbol tables are a large part of what those programs hold. Its profiles
/// drop them, as the landing workflow's jobs do, so that the disk has room for the tests and for
/// the releases that the update suite stages. Taking the two settings out is a decision about that
/// room, so they are held here, in the job's own `env` map, where every step that builds has them,
/// and no step of the job names either of them.
#[test]
fn the_linux_job_of_the_conformance_workflow_builds_its_test_programs_without_symbol_tables() {
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let (missing, naming) = strip_setting_faults(&job(&report, "linux"));
    assert!(
        missing.is_empty(),
        "the Linux job of the conformance workflow does not set {} in its own environment",
        missing[0]
    );
    assert!(
        naming.is_empty(),
        "the Linux job of the conformance workflow has steps that name a strip setting of their own, which can undo the job's: {naming:?}"
    );
}

/// The Linux job's longest suites are the ones that run its disk out, and a figure read before the
/// build says nothing about the lowest point in it. So the job reports the disk twice, as the
/// macOS job does: `begin` after the checkout, which is where the script is, starts the sampling of
/// the free space, and `end` after the report stops it and lists the lowest of each interval. Both
/// let the job go on where they fail, and the closing one runs after a failed or timed-out report,
/// which is the run whose figures matter most, and before the evidence is kept. The opening one has
/// no condition of its own. A step is the one that does the report only where its `run` value
/// starts the script: the same words in another key of a step are never run.
#[test]
fn the_linux_job_of_the_conformance_workflow_reports_the_disk_around_the_build_and_the_report() {
    let report = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let steps = steps_of(&job(&report, "linux"));
    let named = |name: &str| -> Vec<usize> {
        steps
            .iter()
            .enumerate()
            .filter(|(_, step)| value_at(step, 8, "name").as_deref() == Some(name))
            .map(|(at, _)| at)
            .collect()
    };
    let reporting = |mode: &str| -> Vec<usize> {
        let tool = format!("scripts/disk-report.sh {mode} ");
        steps
            .iter()
            .enumerate()
            .filter(|(_, step)| run_lines(step).iter().any(|line| starts(line, &tool)))
            .map(|(at, _)| at)
            .collect()
    };
    let checkout = named("Check out");
    let conformance = named("The conformance report");
    let upload = named("Keep the result and the evidence");
    let begin = reporting("begin");
    let end = reporting("end");
    assert_eq!(
        (checkout.len(), conformance.len(), upload.len()),
        (1, 1, 1),
        "the Linux job of the conformance workflow does not have one step named \"Check out\", one named \"The conformance report\" and one named \"Keep the result and the evidence\""
    );
    assert_eq!(
        begin.len(),
        1,
        "the Linux job of the conformance workflow does not begin the disk report once"
    );
    assert_eq!(
        end.len(),
        1,
        "the Linux job of the conformance workflow does not end the disk report once"
    );
    assert!(
        checkout[0] < begin[0] && begin[0] < conformance[0],
        "the Linux job of the conformance workflow does not begin the disk report after the checkout and before the report"
    );
    assert!(
        conformance[0] < end[0],
        "the Linux job of the conformance workflow does not end the disk report after the report"
    );
    for (at, what) in [(begin[0], "begin"), (end[0], "end")] {
        assert_eq!(
            value_at(&steps[at], 8, "continue-on-error").as_deref(),
            Some("true"),
            "the Linux job's step that does the disk report's {what} does not let the job go on where it fails"
        );
    }
    assert!(
        end[0] < upload[0],
        "the Linux job of the conformance workflow does not end the disk report before the evidence is kept"
    );
    // The step that begins the report runs whenever the job does: any condition of its own could
    // leave the job with no samples.
    assert_eq!(
        step_condition(&steps[begin[0]]),
        None,
        "the Linux job's step that begins the disk report has a condition of its own"
    );
    // The step that ends it runs unless the run is cancelled, so after a failed report. Read as
    // the other cases read a condition: the spaces it is written with do not matter.
    assert_eq!(
        step_condition(&steps[end[0]]),
        Some(compact("${{ !cancelled() }}")),
        "the Linux job's step that ends the disk report does not run after a failed report"
    );
}

/// The paths that the step "Free the disk the build needs" of a job removes, in the order its loop
/// lists them: the lines between `for path in` and the `do` that starts the loop, each without the
/// `\` that continues it.
fn removed_paths(job_text: &str) -> Vec<String> {
    let clearing: Vec<String> = steps_of(job_text)
        .into_iter()
        .filter(|step| {
            value_at(step, 8, "name").as_deref() == Some("Free the disk the build needs")
        })
        .collect();
    assert_eq!(
        clearing.len(),
        1,
        "the job does not have one step named \"Free the disk the build needs\""
    );
    let lines = run_lines(&clearing[0]);
    let Some(first) = lines
        .iter()
        .position(|line| line.starts_with("for path in"))
    else {
        panic!("the step \"Free the disk the build needs\" does not loop over its paths");
    };
    lines[first + 1..]
        .iter()
        .take_while(|line| line.as_str() != "do")
        .map(|line| line.trim_end_matches('\\').trim().to_owned())
        .collect()
}

/// The conformance workflow's Linux job and the landing workflow's rust job run on the same runner
/// image, and each removes from it the paths that neither job starts or reads, with the reasons
/// written beside the list. A path that one job's list has and the other's lacks has its reason in
/// one file only, so the two lists are held equal, path for path.
#[test]
fn the_linux_conformance_job_removes_the_same_paths_as_the_landing_workflows_rust_job() {
    let conformance = fs::read_to_string(repository().join(".github/workflows/conformance.yml"))
        .expect("the conformance workflow");
    let landing = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    let ours = removed_paths(&job(&conformance, "linux"));
    let theirs = removed_paths(&job(&landing, "rust"));
    assert!(
        !ours.is_empty() && !theirs.is_empty(),
        "a job's step lists no path to remove: {ours:?} and {theirs:?}"
    );
    assert_eq!(
        ours, theirs,
        "the Linux job of the conformance workflow removes other paths than the landing workflow's rust job"
    );
}

/// The landing workflow's rust job, the legs of its rust-tests job and its contract-tests job build
/// their test programs and keep them in a target directory each, and the symbol tables are a large
/// part of what those programs hold. Their profiles drop them, so that the disk the job runs on has
/// room for the tests as the workspace grows, and so that each copy that the upgrade suite of the
/// contract job makes of this tree's programs is smaller. Taking the two settings out is a decision
/// about that room, so they are held here, in each job's own `env` map, where every step that
/// builds has them, and no step of those jobs names either of them.
#[test]
fn the_rust_job_builds_its_test_programs_without_symbol_tables() {
    let workflow = fs::read_to_string(repository().join(".github/workflows/core-ci.yml"))
        .expect("the landing workflow");
    assert!(
        jobs_of(&workflow).iter().any(|name| name == "rust-tests"),
        "the landing workflow has no rust-tests job"
    );
    // The `rust-tests` and `contract-tests` jobs build their own test programs, each in its own
    // target directory, so each sets the same two lines in its own `env` as the `rust` job does.
    // The contract job builds the programs of this tree and its upgrade suite copies them, so each
    // copy is smaller.
    for name in ["rust", "rust-tests", "contract-tests"] {
        let (missing, naming) = strip_setting_faults(&job(&workflow, name));
        assert!(
            missing.is_empty(),
            "the {name} job of the landing workflow does not set {} in its own environment",
            missing[0]
        );
        assert!(
            naming.is_empty(),
            "the {name} job of the landing workflow has steps that name a strip setting of their own, which can undo the job's: {naming:?}"
        );
    }
}

/// The variable that names the one directory every test artefact of a run is kept in.
const VARIABLE: &str = "KR_TEST_ARTIFACTS_DIR";

/// How a file that holds the name may hold it.
enum Use {
    /// A reader of the variable, or this case with its list and samples: the name may stand
    /// anywhere in the file.
    Reader,
    /// A setter or a mention: only the lines listed, each as its text with the white space at both
    /// ends taken off, with the number of lines that have exactly that text. A line that is not
    /// listed fails, and so does a listed line that is gone or that stands another number of
    /// times.
    Lines(&'static [(&'static str, usize)]),
}

/// A file that may hold the name, and how.
struct Listed {
    path: &'static str,
    uses: Use,
}

const fn reader(path: &'static str) -> Listed {
    Listed {
        path,
        uses: Use::Reader,
    }
}

const fn lines(path: &'static str, lines: &'static [(&'static str, usize)]) -> Listed {
    Listed {
        path,
        uses: Use::Lines(lines),
    }
}

/// Every file of the repository that holds the name, in the order of their paths, with one comment
/// line for each that says why it may. This is the one place that decides it: a new use of the
/// variable anywhere, or a changed line that holds the name, is a change to this list.
const LIST: &[Listed] = &[
    // Sets the folder in each job's `env:` (a Windows step in `GITHUB_ENV`) and uploads it as `path:`.
    lines(
        ".github/workflows/conformance.yml",
        &[
            ("KR_TEST_ARTIFACTS_DIR: /tmp/kr-conformance-evidence", 2),
            ("path: ${{ env.KR_TEST_ARTIFACTS_DIR }}", 6),
            (
                r#""KR_TEST_ARTIFACTS_DIR=$temporary\kr-conformance-evidence" >> $env:GITHUB_ENV"#,
                1,
            ),
        ],
    ),
    // Sets the folder in `env:` (Windows in `GITHUB_ENV`, one shell step by `export`), uploads it as `path:`.
    lines(
        ".github/workflows/core-ci.yml",
        &[
            ("KR_TEST_ARTIFACTS_DIR: /tmp/kr-test-artifacts", 2),
            (
                r#"# `KR_TEST_ARTIFACTS_DIR`, which "Keep the deployment legs' logs" below uploads, with the"#,
                1,
            ),
            (
                r#""KR_TEST_ARTIFACTS_DIR=$temporary\kr-test-artifacts" >> $env:GITHUB_ENV"#,
                1,
            ),
            ("path: ${{ env.KR_TEST_ARTIFACTS_DIR }}", 20),
            ("${{ env.KR_TEST_ARTIFACTS_DIR }}", 2),
            ("${{ env.KR_TEST_ARTIFACTS_DIR }}/deployment-*", 2),
            ("${{ env.KR_TEST_ARTIFACTS_DIR }}/m1b-*", 2),
            ("!${{ env.KR_TEST_ARTIFACTS_DIR }}/deployment-*", 2),
            ("!${{ env.KR_TEST_ARTIFACTS_DIR }}/m1b-*", 2),
            ("KR_TEST_ARTIFACTS_DIR: /tmp/kr-shell-qualification", 1),
            (
                r#"export KR_TEST_ARTIFACTS_DIR="$RUNNER_TEMP/kr-shell-qualification-second""#,
                1,
            ),
        ],
    ),
    // Sets the folder in `GITHUB_ENV` for the Windows steps and uploads it, which holds the log.
    lines(
        ".github/workflows/wsl-acceptance.yml",
        &[
            (
                r#""KR_TEST_ARTIFACTS_DIR=$directory" >> $env:GITHUB_ENV"#,
                1,
            ),
            ("${{ env.KR_TEST_ARTIFACTS_DIR }}", 1),
        ],
    ),
    // Reader: the one reader of the variable for TypeScript.
    reader("apps/companion/e2e/evidence.ts"),
    // The TypeScript reader's own cases: they set the variable and match its name in the refusal.
    // A line puts the name into a constant, so each later use of the constant in this file passes
    // unseen: the file is read as a reader's cases.
    lines(
        "apps/companion/test/artefacts-dir.test.ts",
        &[
            (
                "// KR-REQ-27.03: the reader of `KR_TEST_ARTIFACTS_DIR` for TypeScript refuses a value outside this",
                1,
            ),
            ("const VARIABLE = 'KR_TEST_ARTIFACTS_DIR'", 1),
            (
                "expect(() => read(elsewhere)).toThrow(/KR_TEST_ARTIFACTS_DIR.*temporary roots/s)",
                1,
            ),
            (
                "expect(() => read(value)).toThrow(/KR_TEST_ARTIFACTS_DIR.*temporary roots/s)",
                1,
            ),
        ],
    ),
    // A comment that says where the run's figures are kept.
    lines(
        "crates/kr-term/tests/perf.rs",
        &[(
            "/// release run's evidence to be kept. `KR_TEST_ARTIFACTS_DIR` is where this build puts that, and a",
            1,
        )],
    ),
    // A comment that says where the run's figures are kept.
    lines(
        "crates/kr-transport/tests/support/conditions.rs",
        &[(
            "/// release run's evidence to be kept. `KR_TEST_ARTIFACTS_DIR` is where this build puts that, and a",
            1,
        )],
    ),
    // A comment that says where the measurements' record is kept.
    lines(
        "crates/kr-worker/benches/input_latency.rs",
        &[(
            "/// The record these measurements' figures are kept in, under `KR_TEST_ARTIFACTS_DIR`.",
            1,
        )],
    ),
    // A comment that says where the suite's record is kept.
    lines(
        "crates/kr-worker/tests/performance.rs",
        &[(
            "/// The record this suite's figures are kept in, under `KR_TEST_ARTIFACTS_DIR`.",
            1,
        )],
    ),
    // A document that names the variable where the client suites keep their output.
    lines(
        "docs/client/README.md",
        &[(
            "under the directory `KR_TEST_ARTIFACTS_DIR` names, so a leg that failed keeps its whole output and",
            1,
        )],
    ),
    // A document that names the variable where the mobile suites keep their screenshots.
    lines(
        "docs/client/mobile.md",
        &[
            (
                "`companion-screenshots` in the directory `KR_TEST_ARTIFACTS_DIR` names. `scripts/check-test-evidence.sh`",
                1,
            ),
            (
                "the directory `KR_TEST_ARTIFACTS_DIR` names. `KR_IOS_DEVICE` chooses the simulator.",
                1,
            ),
        ],
    ),
    // A document that names the variable as the evidence directory of the report and of the workflow,
    // and as what the report gives a step and the command of a test does not.
    lines(
        "docs/conformance/README.md",
        &[
            (
                "The evidence directory is `KR_TEST_ARTIFACTS_DIR`, or a new directory under the platform's temporary",
                1,
            ),
            (
                "step of the report runs with `KR_TEST_ARTIFACTS_DIR` naming the same directory, so what a test",
                1,
            ),
            (
                "`KR_TEST_ARTIFACTS_DIR`, `CARGO_TERM_COLOR`, `KR_CONFORMANCE_STEP`, `KR_CONFORMANCE_RECORDS`,",
                1,
            ),
            (
                "`KR_TEST_ARTIFACTS_DIR` and collected into the CI artifact store. The landing workflow",
                1,
            ),
            (
                "`KR_TEST_ARTIFACTS_DIR` and uploads that directory: `companion-e2e-evidence-<runner>-<shard>-<attempt>`",
                1,
            ),
            (
                "The command does not give what the report gives the step: `KR_TEST_ARTIFACTS_DIR`,",
                1,
            ),
            (
                "A performance test that records its figure under `KR_TEST_ARTIFACTS_DIR`, as a Markdown section",
                1,
            ),
        ],
    ),
    // A document that names the variable where the host suite keeps its evidence.
    lines(
        "docs/host/README.md",
        &[(
            "`KR_TEST_ARTIFACTS_DIR`, and it asks for no account of any kind. It needs macOS and a person",
            1,
        )],
    ),
    // A document that names the variable where the performance figures are kept.
    lines(
        "docs/performance/README.md",
        &[
            (
                "`kr-controller-reconnect.md` in the directory `KR_TEST_ARTIFACTS_DIR` names, in the form the records below take: the build, the operating system",
                1,
            ),
            (
                "Every measurement of `scripts/bench-all.sh` writes each figure under `KR_TEST_ARTIFACTS_DIR` as a",
                1,
            ),
        ],
    ),
    // A document that names the variable where the qualification keeps its evidence.
    lines(
        "docs/shell-integration/qualification.md",
        &[
            (
                "every case. Its evidence goes to the directory `KR_TEST_ARTIFACTS_DIR` names, including",
                1,
            ),
            (
                "evidence to `KR_TEST_ARTIFACTS_DIR`, or, where that is unset, to a directory it makes for itself in",
                1,
            ),
        ],
    ),
    // A document that names the variable where each run writes its figures and its verdict.
    lines(
        "docs/terminal/README.md",
        &[(
            "Each run writes its host, its figures and its verdict to the directory `KR_TEST_ARTIFACTS_DIR`",
            1,
        )],
    ),
    // Reader: the one reader of the variable for PowerShell.
    reader("scripts/artifacts-dir.ps1"),
    // Comments that say where every measurement writes its figures.
    lines(
        "scripts/bench-all.sh",
        &[
            (
                "# Every measurement writes its figures under KR_TEST_ARTIFACTS_DIR as Markdown sections headed by",
                1,
            ),
            (
                "# KR_TEST_ARTIFACTS_DIR is not set, the run makes a directory of its own and says where it is.",
                1,
            ),
        ],
    ),
    // A comment that says which directory holds the collected screenshots.
    lines(
        "scripts/check-test-evidence.sh",
        &[(
            "# Section 21 collects the screenshots of the tests into one directory, `KR_TEST_ARTIFACTS_DIR`,",
            1,
        )],
    ),
    // The variable is unset for the one read that makes a directory of the reader's own, and the
    // reader's line that it is not set is kept only where the run named none.
    lines(
        "scripts/disk-report.sh",
        &[
            (
                r#"made="$(unset KR_TEST_ARTIFACTS_DIR; kr_artifacts_dir 2>&1 && printf '%s' "$kr_artifacts")" || {"#,
                1,
            ),
            (
                r#"[ "${KR_TEST_ARTIFACTS_DIR+set}" = set ] || printf '%s\n' "${made%$'\n'*}" >&2"#,
                1,
            ),
        ],
    ),
    // Starts a program with the variable set to the reader's own directory.
    lines(
        "scripts/e2e-fence.sh",
        &[(r#"if ! KR_TEST_ARTIFACTS_DIR="$artifacts" \"#, 1)],
    ),
    // Starts the update suite with the variable set to a folder of its own under its work folder.
    lines(
        "scripts/e2e-update.sh",
        &[(
            r#"KR_E2E_PROGRAMS="$programs" KR_E2E_STATE="$work/state-permissions" KR_TEST_ARTIFACTS_DIR="$work/artifacts" \"#,
            1,
        )],
    ),
    // Starts the device script with the variable set to a folder under the reader's directory.
    lines(
        "scripts/e2e-voice-call-device.sh",
        &[(
            r#"KR_HARNESS_PLATFORM="$platform" KR_TEST_ARTIFACTS_DIR="$artefacts" \"#,
            1,
        )],
    ),
    // A comment that says where every artefact is written.
    lines(
        "scripts/e2e-wsl.sh",
        &[(
            "# Every artefact is written under the directory KR_TEST_ARTIFACTS_DIR names. The Windows",
            1,
        )],
    ),
    // Reader: the one reader of the variable for shell.
    reader("scripts/lib/artifacts-dir.sh"),
    // Starts the release check with the variable set to a temporary folder it made.
    lines(
        "scripts/lib/store-build.sh",
        &[(
            r#"KR_TEST_ARTIFACTS_DIR="$evidence" KR_RELEASE_APK="$package" bash "$repository/scripts/e2e-android-release.sh" \"#,
            1,
        )],
    ),
    // Gives the suites a directory under the run's own temporary folder, for the records that the
    // script then appends to the directory that the caller named.
    lines(
        "scripts/performance.sh",
        &[
            (
                r#"made="$(unset KR_TEST_ARTIFACTS_DIR; kr_artifacts_dir 2>&1 && printf '%s' "$kr_artifacts")" || {"#,
                1,
            ),
            (r#"export KR_TEST_ARTIFACTS_DIR="$run_evidence""#, 1),
        ],
    ),
    // A comment that says where the evidence directory is.
    lines(
        "scripts/run-conformance.sh",
        &[(
            "# The evidence directory is KR_TEST_ARTIFACTS_DIR, or a new directory under the platform's",
            1,
        )],
    ),
    // Comments on where the performance figures are recorded and the rule that confines the folder.
    lines(
        "tests/conformance/src/evidence.rs",
        &[
            (
                "//! The figures the performance tests record under `KR_TEST_ARTIFACTS_DIR`, and the rule for where",
                1,
            ),
            (
                "/// files. The rule is the one every reader of `KR_TEST_ARTIFACTS_DIR` applies, from",
                1,
            ),
        ],
    ),
    // The loader refuses a plan that sets the name: the report sets it for each step.
    lines(
        "tests/conformance/src/plan_file.rs",
        &[(r#"if upper == "KR_TEST_ARTIFACTS_DIR" {"#, 1)],
    ),
    // The report passes the checked evidence directory to each step it starts.
    lines(
        "tests/conformance/src/run.rs",
        &[
            (
                "//! output in a log of its own under the evidence directory, `KR_TEST_ARTIFACTS_DIR` naming that directory, so what a test records beside",
                1,
            ),
            (r#".env("KR_TEST_ARTIFACTS_DIR", self.evidence)"#, 1),
        ],
    ),
    // A comment on where a known difference is recorded.
    lines(
        "tests/conformance/tests/applications/harness.rs",
        &[(
            "/// a section of its own, never as a pass. Where `KR_TEST_ARTIFACTS_DIR` is not set the record is",
            1,
        )],
    ),
    // The shell and PowerShell readers' own cases: they set the variable and read it back from the child.
    // A line puts the name into a constant, so each later use of the constant in this file passes
    // unseen: the file is read as a reader's cases.
    lines(
        "tests/conformance/tests/artifacts_readers.rs",
        &[
            (
                "//! KR-REQ-27.03: the readers of `KR_TEST_ARTIFACTS_DIR` for shell and for PowerShell.",
                1,
            ),
            (r#"const VARIABLE: &str = "KR_TEST_ARTIFACTS_DIR";"#, 1),
            (
                "/// What `KR_TEST_ARTIFACTS_DIR` was once the reader had run.",
                1,
            ),
            (
                r##"printf 'directory=%s\nexported=%s\n' "$kr_artifacts" "$(printenv KR_TEST_ARTIFACTS_DIR)""#,"##,
                1,
            ),
            (
                r##""exported=$([System.Environment]::GetEnvironmentVariable('KR_TEST_ARTIFACTS_DIR'))""#,"##,
                1,
            ),
        ],
    ),
    // Reader: this case: its list and its samples spell the name.
    reader("tests/conformance/tests/ci_evidence.rs"),
    // The cases set the variable for the device scripts they start, under their own temporary folder.
    lines(
        "tests/conformance/tests/device_scripts.rs",
        &[
            (
                r#".env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"))"#,
                1,
            ),
            (
                r#".env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"));"#,
                1,
            ),
        ],
    ),
    // The case sets the variable for the closing disk report, under its own temporary folder, where
    // a reader it writes stands in for the system's log.
    lines(
        "tests/conformance/tests/disk_report.rs",
        &[
            (
                r#"export RUNNER_ENVIRONMENT=github-hosted KR_TEST_ARTIFACTS_DIR='{evidence}' \"#,
                1,
            ),
            (r#"command.env("KR_TEST_ARTIFACTS_DIR", value);"#, 1),
            (
                r#"Some(value) => format!("mkdir -p '{value}'\nexport KR_TEST_ARTIFACTS_DIR='{value}'\n"),"#,
                1,
            ),
            (
                r#"Some(value) => format!("export KR_TEST_ARTIFACTS_DIR='{value}'\n"),"#,
                1,
            ),
            (r#"None => "unset KR_TEST_ARTIFACTS_DIR\n".to_owned(),"#, 2),
            (
                r#""unset KR_TEST_ARTIFACTS_DIR\nexport TMPDIR='{}'\nread_evidence 2> /dev/null\n\"#,
                1,
            ),
        ],
    ),
    // The case sets the variable for the program it starts, under its own temporary folder.
    lines(
        "tests/conformance/tests/fetch.rs",
        &[(
            r#".env("KR_TEST_ARTIFACTS_DIR", self.path("tmp/evidence"))"#,
            1,
        )],
    ),
    // The cases set the variable for the backup script they start, under their own temporary folder.
    lines(
        "tests/conformance/tests/launcher_callers.rs",
        &[(
            r#".env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"))"#,
            1,
        )],
    ),
    // The case that holds a plan to refuse the names the report sets lists this one among them.
    lines(
        "tests/conformance/tests/plan_file.rs",
        &[(r#""KR_TEST_ARTIFACTS_DIR","#, 1)],
    ),
    // The case sets the variable for the program it starts, under the temporary folder.
    lines(
        "tests/e2e/m1b/tests/origin.rs",
        &[(r#".env("KR_TEST_ARTIFACTS_DIR", &artefacts)"#, 1)],
    ),
    // A comment on where the measured figures are recorded.
    lines(
        "tests/perf/src/lib.rs",
        &[(
            "//! under `KR_TEST_ARTIFACTS_DIR`, headed by the identifier it measures. [`process`] reads what the",
            1,
        )],
    ),
    // Comments on where the figures are appended and on an unset run.
    lines(
        "tests/perf/src/record.rs",
        &[
            (
                "//! [`report`] prints them and appends them under `KR_TEST_ARTIFACTS_DIR` as one Markdown section",
                1,
            ),
            (
                "/// A run that has not set `KR_TEST_ARTIFACTS_DIR` keeps the section in a directory of its own under",
                1,
            ),
        ],
    ),
    // Runs the benchmark script with stand-in suites and sets the variable to a folder under the
    // case's temporary folder; the stand-in suite appends the records the case wrote to it.
    lines(
        "tests/perf/tests/bench_all.rs",
        &[
            (
                r#"[ -f "$f" ] && cat "$f" >> "$KR_TEST_ARTIFACTS_DIR/${f##*/rec-$step.}""#,
                1,
            ),
            (r#".env("KR_TEST_ARTIFACTS_DIR", &evidence)"#, 1),
        ],
    ),
    // Runs the performance script with a stand-in measurement, with the variable set to a folder
    // under its temporary folder, or removed; the stand-in for a process that records late reads it.
    lines(
        "tests/perf/tests/evidence.rs",
        &[
            (r#".env_remove("KR_TEST_ARTIFACTS_DIR");"#, 1),
            (r#"command.env("KR_TEST_ARTIFACTS_DIR", evidence);"#, 1),
            (r#"evidence="$KR_TEST_ARTIFACTS_DIR""#, 1),
        ],
    ),
    // Runs the performance script with the evidence variable removed: its temporary folder is the
    // case's own.
    lines(
        "tests/perf/tests/settle.rs",
        &[(r#".env_remove("KR_TEST_ARTIFACTS_DIR")"#, 1)],
    ),
    // A comment on where the stress figures are recorded.
    lines(
        "tests/perf/tests/stress.rs",
        &[(
            "//! Each figure is recorded in `kr-perf-stress.md` under `KR_TEST_ARTIFACTS_DIR`, headed by the",
            1,
        )],
    ),
    // Starts a case of the calling program as a caller does that names an evidence directory under
    // its own temporary folder.
    lines(
        "tests/perf/tests/support/mod.rs",
        &[(
            r#".env("KR_TEST_ARTIFACTS_DIR", physical.join("evidence"))"#,
            1,
        )],
    ),
    // Runs the performance script with the evidence variable removed: its temporary folder is the
    // case's own.
    lines(
        "tests/perf/tests/survivors.rs",
        &[(r#".env_remove("KR_TEST_ARTIFACTS_DIR")"#, 1)],
    ),
    // Reader: the one reader of the variable for Rust.
    reader("tests/support/artifacts/src/lib.rs"),
];

/// The encodings in which `bytes` hold the name, in any ASCII letter case (Windows and a
/// workflow's expressions read a name without regard to case): UTF-8 (which is also every encoding
/// that keeps ASCII as it is), and UTF-16 and UTF-32 in both byte orders. The bytes are searched
/// as they are: nothing of the file's language is read.
fn encodings_naming(bytes: &[u8]) -> Vec<&'static str> {
    let name = VARIABLE.as_bytes();
    // Each encoding, the width of one character in it and the place of the letter in that width.
    [
        ("UTF-8", 1, 0),
        ("UTF-16LE", 2, 0),
        ("UTF-16BE", 2, 1),
        ("UTF-32LE", 4, 0),
        ("UTF-32BE", 4, 3),
    ]
    .into_iter()
    .filter(|&(_, width, letter)| {
        bytes.windows(width * name.len()).any(|window| {
            window.chunks(width).zip(name).all(|(unit, wanted)| {
                unit.iter().enumerate().all(|(place, byte)| {
                    if place == letter {
                        byte.eq_ignore_ascii_case(wanted)
                    } else {
                        *byte == 0
                    }
                })
            })
        })
    })
    .map(|(encoding, ..)| encoding)
    .collect()
}

/// The lines of the file, read as UTF-8, that hold the name: each with its number from 1 and its
/// text with the white space at both ends taken off. A line ends at a line feed and nowhere else,
/// so a line that is cut by another line terminator is one line whose text does not match.
fn lines_naming(bytes: &[u8]) -> Vec<(usize, String)> {
    String::from_utf8_lossy(bytes)
        .split('\n')
        .enumerate()
        .filter(|(_, line)| line.to_ascii_uppercase().contains(VARIABLE))
        .map(|(at, line)| (at + 1, line.trim().to_owned()))
        .collect()
}

/// What is wrong with a file that holds the name and is on no list: one finding for each line, and
/// one for each other encoding that holds it.
fn unlisted(path: &str, bytes: &[u8], encodings: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = lines_naming(bytes)
        .into_iter()
        .map(|(number, text)| {
            format!("{path}:{number}: holds {VARIABLE} and is on no list: {text}")
        })
        .collect();
    for encoding in encodings.iter().filter(|&&encoding| encoding != "UTF-8") {
        found.push(format!(
            "{path}: holds {VARIABLE} in {encoding} and is on no list"
        ));
    }
    found
}

/// What is wrong with a file that holds the name and lists its lines.
fn against(path: &str, bytes: &[u8], encodings: &[&str], listed: &[(&str, usize)]) -> Vec<String> {
    let mut found = Vec::new();
    for encoding in encodings.iter().filter(|&&encoding| encoding != "UTF-8") {
        found.push(format!(
            "{path}: holds {VARIABLE} in {encoding}, which no listed line can be"
        ));
    }
    let held = lines_naming(bytes);
    for (number, text) in &held {
        if !listed.iter().any(|(line, _)| line == text) {
            found.push(format!(
                "{path}:{number}: a line that holds {VARIABLE} and is not on the list: {text}"
            ));
        }
    }
    for (line, wanted) in listed {
        let present = held.iter().filter(|(_, text)| text == line).count();
        if present != *wanted {
            found.push(format!(
                "{path}: the list has {wanted} line(s) `{line}` and the file has {present}"
            ));
        }
    }
    found
}

/// What is wrong with the files' holding of the name, one finding for each file or line: `files`
/// are files of the repository with their bytes, and `list` says which of them may hold the name
/// and how. A listed file that no longer holds it is a finding too, so that the list cannot fall
/// behind.
fn judge(list: &[Listed], files: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    let mut holding = std::collections::HashSet::new();
    for (path, bytes) in files {
        let encodings = encodings_naming(bytes);
        if encodings.is_empty() {
            continue;
        }
        holding.insert(path.as_str());
        match list.iter().find(|entry| entry.path == path.as_str()) {
            None => found.extend(unlisted(path, bytes, &encodings)),
            Some(Listed {
                uses: Use::Reader, ..
            }) => {}
            Some(Listed {
                uses: Use::Lines(listed),
                ..
            }) => found.extend(against(path, bytes, &encodings, listed)),
        }
    }
    for entry in list {
        if !holding.contains(entry.path) {
            found.push(format!(
                "{}: is on the list and does not hold {VARIABLE}",
                entry.path
            ));
        }
    }
    found
}

/// The files of the checkout, tracked or not yet, as their paths from the repository's root.
fn repository_files(root: &Path) -> Vec<String> {
    let listed = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .expect("git lists the repository's files");
    assert!(listed.status.success(), "git ls-files failed: {listed:?}");
    let mut files: Vec<String> = listed
        .stdout
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8(name.to_vec()).expect("a file name that is text"))
        .collect();
    files.sort();
    files.dedup();
    files
}

/// KR-REQ-27.03, the part about the build's directory: the variable's name stands only in the files
/// of the list above. Every file of the repository is searched for the name as plain bytes (UTF-8,
/// UTF-16 and UTF-32, in any ASCII letter case), whatever its language and whether the name stands
/// in code, a comment, a string or a document: no comment, string, heredoc or workflow structure is
/// read. A file that holds it is a reader, where the name may stand anywhere, or lists each line
/// that holds it as its trimmed text with the number of such lines. A file on no list fails with
/// its path and line; so does a line that is not listed, a listed line that is gone or stands
/// another number of times, and a listed file that no longer holds the name.
///
/// The readers (`kr-test-artifacts` for Rust, `scripts/lib/artifacts-dir.sh`,
/// `scripts/artifacts-dir.ps1`, `apps/companion/e2e/evidence.ts`) refuse a value outside the
/// platform's temporary roots where it is used, so a build fails there whatever way a value took;
/// their own cases run them in `artifacts_readers.rs`, in the reader's crate and in the
/// companion's tests. This case holds what they cannot: that no other file reads the variable.
///
/// Not seen: a name put together at run time or spelled with an escape (no file holds its bytes),
/// and a value that reaches a program in an argument instead of the variable (the conformance
/// runner's `--evidence` passes the same check). A pinned line holds its text and its count, not
/// its place: it can move inside its file (a bare workflow line into the heredoc of a `run:`
/// script) or have a step's `uses:` changed above it, and only the file's diff shows that. A line
/// that puts the name into a constant opens the later uses of that constant in its file, which is
/// why the two files that do so (`artifacts_readers.rs` and `artefacts-dir.test.ts`, each holding
/// the readers' own cases) are said to in their entries.
#[test]
fn the_artifacts_variable_stands_only_in_the_files_the_list_names() {
    let root = repository();
    let mut files = Vec::new();
    for path in repository_files(&root) {
        let file = root.join(&path);
        if !fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        let bytes = fs::read(&file).unwrap_or_else(|error| panic!("{path} is read: {error}"));
        if !encodings_naming(&bytes).is_empty() {
            files.push((path, bytes));
        }
    }
    let found = judge(LIST, &files);
    assert!(found.is_empty(), "{}", found.join("\n"));
}

/// The list is read by people and holds what it says: the paths are in order and each stands once,
/// and every listed line is text with no white space at its ends that holds the name, with a
/// number of lines that is at least one, once in its file's entry.
#[test]
fn the_list_names_each_file_once_and_each_line_as_its_trimmed_text() {
    for pair in LIST.windows(2) {
        assert!(
            pair[0].path < pair[1].path,
            "{} is not before {} in the list",
            pair[0].path,
            pair[1].path
        );
    }
    assert!(!LIST.is_empty());
    for entry in LIST {
        let Use::Lines(listed) = &entry.uses else {
            continue;
        };
        assert!(!listed.is_empty(), "{} lists no line", entry.path);
        for (at, (text, count)) in listed.iter().enumerate() {
            assert_eq!(
                *text,
                text.trim(),
                "{}: `{text}` is not trimmed",
                entry.path
            );
            assert!(
                text.to_ascii_uppercase().contains(VARIABLE) && !text.contains('\n'),
                "{}: `{text}` is not one line that holds {VARIABLE}",
                entry.path
            );
            assert!(*count >= 1, "{}: `{text}` is listed 0 times", entry.path);
            assert!(
                listed[..at].iter().all(|(earlier, _)| earlier != text),
                "{}: `{text}` is listed twice",
                entry.path
            );
        }
    }
}

/// A file as the case reads it: its path and its bytes.
fn file(path: &str, bytes: impl AsRef<[u8]>) -> (String, Vec<u8>) {
    (path.to_owned(), bytes.as_ref().to_vec())
}

/// What the case says of one file that is not on the list: the findings that name its path. No
/// other entry of the list is stale for this one file, so only its own findings are kept.
fn findings_of(path: &str, bytes: impl AsRef<[u8]>) -> Vec<String> {
    assert!(
        LIST.iter().all(|entry| entry.path != path),
        "{path} is on the list, so it is no sample of a file that is not"
    );
    judge(LIST, &[file(path, bytes)])
        .into_iter()
        .filter(|finding| finding.starts_with(&format!("{path}:")))
        .collect()
}

/// Whole file texts that hold the name and are on no list, each spelled the way that once made a
/// scan of the file's language read the name as something else: a comment, a string, a step of a
/// workflow, a write. None has to be read as what it is: each fails because it is on no list.
const SAMPLES: &[(&str, &str, &str)] = &[
    (
        "a read in Rust",
        "tests/e2e/x.rs",
        "let dir = std::env::var_os(\"KR_TEST_ARTIFACTS_DIR\");\n",
    ),
    (
        "a write for a child process in Rust",
        "tests/e2e/x.rs",
        "        .env(\"KR_TEST_ARTIFACTS_DIR\", &evidence)\n",
    ),
    (
        "a default in a shell expansion",
        "scripts/x.sh",
        "artefacts=\"${KR_TEST_ARTIFACTS_DIR:-/tmp/x}\"\n",
    ),
    (
        "a shell assignment whose value reads the variable",
        "scripts/x.sh",
        "KR_TEST_ARTIFACTS_DIR=\"${KR_TEST_ARTIFACTS_DIR:-/tmp/x}\"\n",
    ),
    (
        "a shell assignment",
        "scripts/x.sh",
        "export KR_TEST_ARTIFACTS_DIR=\"$RUNNER_TEMP/x\"\n",
    ),
    (
        "a read of a PowerShell variable",
        "scripts/x.ps1",
        "$evidence = $env:KR_TEST_ARTIFACTS_DIR\n",
    ),
    (
        "a PowerShell assignment whose value becomes an unchecked path",
        "scripts/x.ps1",
        r#"$dir = ($env:KR_TEST_ARTIFACTS_DIR = (Join-Path $env:USERPROFILE 'kr-proof'))
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Set-Content -LiteralPath "$dir/proof.txt" -Value proof
"#,
    ),
    (
        "a PowerShell here-string whose line starts with a number sign",
        "scripts/x.ps1",
        "$dir = @\"\n#$env:KR_TEST_ARTIFACTS_DIR\n\"@\nSet-Content -LiteralPath ($dir.Substring(1) + '/proof.txt') -Value proof\n",
    ),
    (
        "a shell string whose line starts with a number sign",
        "scripts/x.sh",
        "dir=\"\n#$KR_TEST_ARTIFACTS_DIR\n\"\nmkdir -p \"${dir:1}\"\n",
    ),
    (
        "an unquoted heredoc whose line starts with a number sign",
        "scripts/x.sh",
        "dir=\"$(cat <<EOF\n#$KR_TEST_ARTIFACTS_DIR\nEOF\n)\"\n",
    ),
    (
        "a direct read in TypeScript",
        "apps/companion/e2e/x.ts",
        "const dir = process.env.KR_TEST_ARTIFACTS_DIR\n",
    ),
    (
        "a read by a template string whose line holds a comment opener",
        "apps/companion/e2e/x.mjs",
        "import { mkdirSync } from 'node:fs';\n\nconsole.log(`\n/*\n`);\nconst dir = process.env.KR_TEST_ARTIFACTS_DIR;\nmkdirSync(dir);\n",
    ),
    (
        "a destructure of the environment over several lines, with a default",
        "apps/companion/e2e/x.ts",
        "const {\n  KR_TEST_ARTIFACTS_DIR = '/tmp/default'\n} = process.env;\n",
    ),
    (
        "a destructure of the environment over several lines, with a new name",
        "apps/companion/e2e/x.ts",
        "const {\n  KR_TEST_ARTIFACTS_DIR: evidence,\n} = process.env\n",
    ),
    (
        "a destructure of the environment as the parameter of a function",
        "apps/companion/e2e/x.ts",
        "const dir = (({\n  KR_TEST_ARTIFACTS_DIR: dir,\n}) => dir)(process.env)\n",
    ),
    (
        "a read after a division that looks like the start of a regular expression",
        "apps/companion/e2e/x.mjs",
        "import { mkdirSync, writeFileSync } from 'node:fs';\nconst ratio = (1) / \"///\"; const dir = process.env.KR_TEST_ARTIFACTS_DIR;\nmkdirSync(dir, { recursive: true });\nwriteFileSync(`${dir}/proof.txt`, 'proof');\n",
    ),
    (
        "a read inside a raw template after a regular expression",
        "apps/companion/e2e/x.mjs",
        "const dir = String.raw`${/a\\//.test('a/') && process.env.KR_TEST_ARTIFACTS_DIR}`;\n",
    ),
    (
        "a read after a division in a template, then a comment opener in a later string",
        "apps/companion/e2e/x.ts",
        "console.log(`${(bytes * 8) / seconds} bit/s`)\nconst shots = `${root}/*.png`\nconst dir = process.env.KR_TEST_ARTIFACTS_DIR\n/** Lists the shots. */\n",
    ),
    (
        "a read after a division and a line comment that holds a comment opener",
        "apps/companion/e2e/x.ts",
        "const mid = (lo + hi) / 2 // not /* here\nconst dir = process.env.KR_TEST_ARTIFACTS_DIR\n/* done */\n",
    ),
    (
        "a read after a regular expression that holds a slash, behind return",
        "apps/companion/e2e/x.ts",
        "function f() { return /a\\//.test(a) } const dir = process.env.KR_TEST_ARTIFACTS_DIR\n",
    ),
    (
        "a read after a carriage return that ends a line comment",
        "apps/companion/e2e/x.mjs",
        "const n = 0; // note\rconst dir = process.env.KR_TEST_ARTIFACTS_DIR;\n",
    ),
    (
        "a read after a line separator that ends a line comment",
        "apps/companion/e2e/x.mjs",
        "const n = 0; // note\u{2028}const dir = process.env.KR_TEST_ARTIFACTS_DIR;\n",
    ),
    (
        "a read after a paragraph separator that ends a line comment",
        "apps/companion/e2e/x.mjs",
        "const n = 0; // note\u{2029}const dir = process.env.KR_TEST_ARTIFACTS_DIR;\n",
    ),
    (
        "a heredoc whose text looks like an upload step",
        ".github/workflows/x.yml",
        "jobs:\n  a:\n    steps:\n      - run: |\n          dir=\"$(sed -n 's/^ *path: //p' <<'EOF'\n          - uses: actions/upload-artifact@v7\n            with:\n              path: ${{ env.KR_TEST_ARTIFACTS_DIR }}\n          EOF\n          )\"\n          mkdir -p \"$dir\"\n",
    ),
    (
        "a scalar that starts on the line after its key",
        ".github/workflows/x.yml",
        r#"jobs:
  a:
    steps:
      - run:
          |
          dir="$(sed -n 's/^ *path: //p' <<'EOF'
          uses: actions/upload-artifact@v7
          with:
            path: ${{ env.KR_TEST_ARTIFACTS_DIR }}
          EOF
          )"
          mkdir -p "$dir"
          printf proof > "$dir/proof.txt"
"#,
    ),
    (
        "a quoted scalar that starts on the line after its key",
        ".github/workflows/x.yml",
        r#"name: Evidence
on: workflow_dispatch
env:
  KR_TEST_ARTIFACTS_DIR: /home/runner/kr-proof
jobs:
  proof:
    runs-on: ubuntu-latest
    steps:
      - shell: bash
        run:
          "d=$(printf '%s\\n'
          uses: actions/upload-artifact@v7
          with:
            path: ${{ env.KR_TEST_ARTIFACTS_DIR }}
          | tail -n 1); mkdir -p \"$d\"; printf proof > \"$d/proof.txt\""
"#,
    ),
    (
        "a quoted scalar whose lines look like an upload step",
        ".github/workflows/x.yml",
        "jobs:\n  a:\n    steps:\n      - run: \"echo\n          uses: actions/upload-artifact@v7\n          with:\n            path: ${{ env.KR_TEST_ARTIFACTS_DIR }}\"\n",
    ),
    (
        "a script line that starts with a number sign inside a block scalar",
        ".github/workflows/x.yml",
        "jobs:\n  a:\n    steps:\n      - run: |\n          # ${{ env.KR_TEST_ARTIFACTS_DIR }}\n          dir=\"$(sed -n '1s/^# //p' \"$0\")\"\n          mkdir -p \"$dir\"\n",
    ),
    (
        "a script's own line in a workflow",
        ".github/workflows/x.yml",
        "        run: ls \"$KR_TEST_ARTIFACTS_DIR\"\n",
    ),
    (
        "the upload of the directory in a workflow on no list",
        ".github/workflows/x.yml",
        "jobs:\n  a:\n    steps:\n      - uses: actions/upload-artifact@v7\n        with:\n          path: ${{ env.KR_TEST_ARTIFACTS_DIR }}\n",
    ),
    (
        "a key of `env:` in a workflow on no list",
        ".github/workflows/x.yml",
        "env:\n  KR_TEST_ARTIFACTS_DIR: /tmp/kr-test-artifacts\n",
    ),
    (
        "a mention in a document on no list",
        "docs/x.md",
        "Set `KR_TEST_ARTIFACTS_DIR` to a folder under /tmp.\n",
    ),
    (
        "a mention in a comment of a file in a language no table knows",
        "scripts/x.py",
        "# KR_TEST_ARTIFACTS_DIR is read by the reader\n",
    ),
    (
        "a mention in a JSON file",
        "data/x.json",
        "{\"a\": \"KR_TEST_ARTIFACTS_DIR\"}\n",
    ),
    (
        "a read in a file with no extension",
        "scripts/x",
        "echo $KR_TEST_ARTIFACTS_DIR\n",
    ),
    (
        "a mention in a manifest",
        "crates/x/Cargo.toml",
        "# KR_TEST_ARTIFACTS_DIR is read by the reader\n",
    ),
    (
        "a mention in a file of JSX",
        "apps/companion/src/x.tsx",
        "// KR_TEST_ARTIFACTS_DIR is not read here\n",
    ),
    (
        "a read in lower case",
        "scripts/x.ps1",
        "$evidence = $env:kr_test_artifacts_dir\n",
    ),
    (
        "a read in a name that holds the variable's name",
        "tests/e2e/x.rs",
        "let other = std::env::var_os(\"MY_KR_TEST_ARTIFACTS_DIR_COPY\");\n",
    ),
    (
        "a name at the end of a file that has no line feed",
        "scripts/x.sh",
        "echo done; echo $KR_TEST_ARTIFACTS_DIR",
    ),
];

/// A file that holds the name and is on no list fails, whatever its language and wherever the
/// name stands in it: every text that once fooled a scan is a plain failure of the same rule.
#[test]
fn a_file_that_holds_the_name_and_is_on_no_list_fails() {
    let wrong: Vec<String> = SAMPLES
        .iter()
        .filter_map(|&(what, path, text)| {
            let found = findings_of(path, text);
            let holding = text
                .split('\n')
                .filter(|line| line.to_ascii_uppercase().contains(VARIABLE));
            (found.len() != holding.count() || found.is_empty())
                .then(|| format!("{what}: {path} gave {found:?} for:\n{text}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}

/// The name in a file that is not UTF-8 text is found: in UTF-16 and UTF-32, in both byte orders,
/// also among other bytes, and in either letter case.
#[test]
fn a_file_that_holds_the_name_in_utf_16_or_utf_32_or_in_another_letter_case_fails() {
    let name = VARIABLE;
    let units = |text: &str| -> [(&'static str, Vec<u8>); 5] {
        [
            ("UTF-8", text.as_bytes().to_vec()),
            (
                "UTF-16LE",
                text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ),
            (
                "UTF-16BE",
                text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            ),
            (
                "UTF-32LE",
                text.chars()
                    .flat_map(|c| u32::from(c).to_le_bytes())
                    .collect(),
            ),
            (
                "UTF-32BE",
                text.chars()
                    .flat_map(|c| u32::from(c).to_be_bytes())
                    .collect(),
            ),
        ]
    };
    for spelling in [name, "kr_test_artifacts_dir", "Kr_Test_Artifacts_Dir"] {
        for (encoding, bytes) in units(spelling) {
            // The file ends with the name, so that no encoding is seen through another's reading.
            let found = findings_of("scripts/x.sh", &bytes);
            assert!(!found.is_empty(), "{spelling} in {encoding} is not found");
            let mut among = b"\xff\xfe binary \x00\x01".to_vec();
            among.extend_from_slice(&bytes);
            among.extend_from_slice(b"\n\x00\xff");
            assert!(
                !findings_of("data/x.bin", &among).is_empty(),
                "{spelling} in {encoding} among other bytes is not found"
            );
        }
    }
    // A near miss is no name, in UTF-8 or in UTF-16.
    assert!(findings_of("scripts/x.sh", "KR_TEST_ARTIFACTS\n").is_empty());
    assert!(
        findings_of(
            "scripts/x.sh",
            "K\0R\0_\0T\0E\0S\0T\0_\0A\0R\0T\0I\0F\0A\0C\0T\0S\0\0\0"
        )
        .is_empty()
    );
    // A file of the list that holds a line and also holds the name in UTF-16 fails.
    let list = [lines("scripts/y.sh", &[("echo $KR_TEST_ARTIFACTS_DIR", 1)])];
    let mut text = b"echo $KR_TEST_ARTIFACTS_DIR\n".to_vec();
    assert!(judge(&list, &[file("scripts/y.sh", &text)]).is_empty());
    text.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
    assert!(!judge(&list, &[file("scripts/y.sh", &text)]).is_empty());
}

/// The reader of a file is matched by its whole path.
#[test]
fn a_file_that_only_looks_like_a_reader_is_not_one() {
    let list = [reader("scripts/lib/x.sh")];
    let text = "const dir = process.env.KR_TEST_ARTIFACTS_DIR\n";
    assert!(judge(&list, &[file("scripts/lib/x.sh", text)]).is_empty());
    for path in [
        "other/scripts/lib/x.sh",
        "scripts/lib/x.sh.bak",
        "scripts/lib/x.sh/y.sh",
        "scripts/lib",
        "Scripts/lib/x.sh",
        "scripts/lib/X.sh",
        "x.sh",
    ] {
        let found = judge(&list, &[file("scripts/lib/x.sh", text), file(path, text)]);
        assert!(
            found
                .iter()
                .any(|finding| finding.starts_with(&format!("{path}:"))),
            "{path} passed as a reader: {found:?}"
        );
    }
}

/// A file that lists its lines holds those lines, each as often as listed, and no other line that
/// holds the name; and one positive sample of each class passes.
#[test]
fn a_listed_file_holds_exactly_its_listed_lines() {
    let list = [
        reader("scripts/lib/x.sh"),
        lines(
            "scripts/y.sh",
            &[
                ("export KR_TEST_ARTIFACTS_DIR=\"$dir\"", 1),
                ("# KR_TEST_ARTIFACTS_DIR is set above.", 2),
            ],
        ),
    ];
    let reader_text = "echo hi\nconst dir = process.env.KR_TEST_ARTIFACTS_DIR\n";
    let listed = |extra: &str| {
        format!(
            "#!/bin/sh\n  export KR_TEST_ARTIFACTS_DIR=\"$dir\"\r\n# KR_TEST_ARTIFACTS_DIR is set above.\n\t# KR_TEST_ARTIFACTS_DIR is set above.   \n{extra}"
        )
    };
    let run = |text: &str| {
        judge(
            &list,
            &[
                file("scripts/lib/x.sh", reader_text),
                file("scripts/y.sh", text),
            ],
        )
    };
    // The positive sample of each class.
    assert_eq!(run(&listed("")), Vec::<String>::new());
    // A line that holds the name and is not listed fails with its file and line.
    let added = run(&listed("echo $KR_TEST_ARTIFACTS_DIR\n"));
    assert_eq!(added.len(), 1, "{added:?}");
    assert!(added[0].starts_with("scripts/y.sh:5:"), "{added:?}");
    // A listed line that stands once more fails, whether it was listed once or twice.
    for copy in [
        "export KR_TEST_ARTIFACTS_DIR=\"$dir\"",
        "# KR_TEST_ARTIFACTS_DIR is set above.",
    ] {
        assert!(!run(&listed(&format!("{copy}\n"))).is_empty(), "{copy}");
    }
    // A listed line that is gone fails, and so does the last of two of a line that is listed twice.
    let text = listed("");
    for gone in [
        "  export KR_TEST_ARTIFACTS_DIR=\"$dir\"\r\n",
        "\t# KR_TEST_ARTIFACTS_DIR is set above.   \n",
    ] {
        let found = run(&text.replace(gone, ""));
        assert!(!found.is_empty(), "no finding when {gone:?} is gone");
        assert!(
            found.iter().any(|f| f.contains("the list has")),
            "{found:?}"
        );
    }
    // A listed file that no longer holds the name, or is not there, fails.
    let found = run("#!/bin/sh\necho hi\n");
    assert!(
        found
            .iter()
            .any(|f| f.starts_with("scripts/y.sh: is on the list")),
        "{found:?}"
    );
    let found = judge(&list, &[file("scripts/lib/x.sh", reader_text)]);
    assert!(
        found
            .iter()
            .any(|f| f.starts_with("scripts/y.sh: is on the list")),
        "{found:?}"
    );
    // The text of a listed line is matched as a whole line, in its letter case, and a line that
    // another line terminator cuts is one line.
    for other in [
        "export KR_TEST_ARTIFACTS_DIR=\"$dir\"; rm -rf x\n",
        "rm -rf x; export KR_TEST_ARTIFACTS_DIR=\"$dir\"\n",
        "export KR_TEST_ARTIFACTS_DIR=\"$dir\"\u{2028}rm -rf x\n",
        "rm -rf x\u{2028}export KR_TEST_ARTIFACTS_DIR=\"$dir\"\n",
        "rm -rf x\rexport KR_TEST_ARTIFACTS_DIR=\"$dir\"\n",
        "export kr_test_artifacts_dir=\"$dir\"\n",
        "\u{feff}export KR_TEST_ARTIFACTS_DIR=\"$dir\"\n",
    ] {
        assert!(!run(&listed(other)).is_empty(), "{other:?} passed");
    }
    // A file on no list does not pass because its lines are another file's listed lines.
    let elsewhere = judge(
        &list,
        &[
            file("scripts/z.sh", listed("")),
            file("scripts/y.sh", listed("")),
            file("scripts/lib/x.sh", reader_text),
        ],
    );
    assert!(
        elsewhere.iter().any(|f| f.starts_with("scripts/z.sh:")),
        "{elsewhere:?}"
    );
}

/// The scheduled workflows leave the hosted macOS runners to a landing run: each has a first job
/// that runs the wait script's self-test and then the wait, with a read-only token and the event
/// that started the run, and every macOS job `needs` it. Those jobs run whatever the wait came
/// to, so a fault in the wait never costs a night's run, and the wait step's limit is over the
/// script's own bound, so the script ends first and says why.
#[test]
fn the_scheduled_workflows_wait_for_a_landing_run_before_their_macos_jobs() {
    let script = fs::read_to_string(repository().join("scripts/wait-for-core-ci.sh"))
        .expect("the wait script");
    let bound: u32 = script
        .lines()
        .find_map(|line| line.split("KR_WAIT_MAX_SECONDS:-").nth(1))
        .and_then(|rest| rest.split('}').next())
        .and_then(|digits| digits.parse().ok())
        .expect("the script's default bound");
    for (file, macos_job) in [
        ("conformance.yml", "macos"),
        ("release-baselines.yml", "floors"),
    ] {
        let workflow = fs::read_to_string(repository().join(".github/workflows").join(file))
            .expect("a workflow");
        let wait = job(&workflow, "wait-for-core-ci");
        let lines: Vec<&str> = wait.lines().map(str::trim).collect();
        for needed in [
            "actions: read",
            "contents: read",
            "GH_TOKEN: ${{ github.token }}",
            "KR_WAIT_EVENT: ${{ github.event_name }}",
            "run: bash scripts/wait-for-core-ci.sh --self-test",
            "run: bash scripts/wait-for-core-ci.sh",
        ] {
            assert!(
                lines.contains(&needed),
                "the wait job of {file} has no line `{needed}`"
            );
        }
        assert!(
            !wait.contains("write"),
            "the wait job of {file} takes a permission to write"
        );
        let steps = steps_of(&wait);
        let waiting = steps
            .iter()
            .find(|step| {
                step.lines()
                    .any(|line| line.trim() == "run: bash scripts/wait-for-core-ci.sh")
            })
            .unwrap_or_else(|| panic!("the wait job of {file} has no step that waits"));
        let limit: u32 = value_at(waiting, 8, "timeout-minutes")
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("the waiting step of {file} has no limit"));
        assert!(
            limit * 60 > bound,
            "the waiting step of {file} ends at {limit} minutes, before the script's bound of {bound} seconds"
        );
        let head = header(&job(&workflow, macos_job));
        assert_eq!(
            value_at(&head, 4, "needs").as_deref(),
            Some("wait-for-core-ci"),
            "the {macos_job} job of {file} does not wait for the wait job"
        );
        assert!(
            value_at(&head, 4, "if").is_some_and(|condition| condition.contains("!cancelled()")),
            "the {macos_job} job of {file} does not run when the wait job fails"
        );
    }
}
