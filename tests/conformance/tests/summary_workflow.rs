//! How core's own report is produced and how its public summary is kept, read as text, line by
//! line: the two producers say where the program came from, and each job of the conformance
//! workflow writes the summary after the report and keeps it as an artifact of its own slot.
//!
//! The cases read the script and the workflow as text, so a reformatting fails them loudly.

use std::path::{Path, PathBuf};

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repository().join(path)).expect("a file of the repository")
}

/// The lines of `text` that are not comments.
fn code(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect()
}

/// The text of one job of the workflow: from its header to the next job's.
fn job(workflow: &str, name: &str) -> String {
    let header = format!("  {name}:");
    let mut inside = false;
    let mut lines = Vec::new();
    for line in workflow.lines() {
        let is_header = line.starts_with("  ")
            && !line.starts_with("   ")
            && line.trim_end().ends_with(':')
            && !line.trim_start().starts_with('#');
        if line == header {
            inside = true;
        } else if inside && is_header {
            break;
        }
        if inside {
            lines.push(line);
        }
    }
    assert!(!lines.is_empty(), "the workflow has a job named {name}");
    lines.join("\n")
}

/// The steps of a job: each from its `- name:` line to the next step's.
fn steps(job: &str) -> Vec<String> {
    let mut found: Vec<Vec<&str>> = Vec::new();
    for line in job.lines() {
        if line.starts_with("      - name: ") {
            found.push(Vec::new());
        }
        if let Some(step) = found.last_mut() {
            step.push(line);
        }
    }
    found.into_iter().map(|lines| lines.join("\n")).collect()
}

fn name_of(step: &str) -> &str {
    step.lines()
        .next()
        .and_then(|line| line.strip_prefix("      - name: "))
        .expect("a step has a name")
}

/// KR-REQ-29.01: core's own producers build the program from the tested tree and say so: both pass
/// `--tool-source tree`, and neither declares a release.
#[test]
fn both_producers_declare_that_the_program_is_the_tested_trees_build() {
    let script = read("scripts/run-conformance.sh");
    let script = code(&script);
    assert!(
        script
            .iter()
            .any(|line| line.contains("arguments=(run ") && line.contains("--tool-source tree")),
        "the script's argument list for run holds --tool-source tree"
    );
    assert!(
        script.iter().all(|line| !line.contains("--tool-release")),
        "the script declares no release"
    );
    let workflow = read(".github/workflows/conformance.yml");
    let windows = job(&workflow, "windows");
    let runs: Vec<&str> = code(&windows)
        .into_iter()
        .filter(|line| line.contains("& $runner run "))
        .collect();
    assert_eq!(runs.len(), 1, "the Windows job starts the report once");
    assert!(
        runs[0].contains("--tool-source tree"),
        "the Windows step passes --tool-source tree: {}",
        runs[0]
    );
    assert!(
        code(&workflow)
            .iter()
            .all(|line| !line.contains("--tool-release")),
        "the workflow declares no release"
    );
}

/// KR-REQ-29.01: each job writes the summary right after the report and before the evidence
/// uploads, as four steps in order: the summary, its upload, the pause and the second try, each
/// limited to 2 minutes. The summary is written into a folder of its own, never into the evidence
/// directory that the evidence upload keeps whole, and the uploads run only where it was written.
#[test]
fn each_job_writes_the_summary_after_the_report_and_keeps_it_by_slot() {
    let workflow = read(".github/workflows/conformance.yml");
    for platform in ["linux", "macos", "windows"] {
        let text = job(&workflow, platform);
        let all = steps(&text);
        let names: Vec<&str> = all.iter().map(|step| name_of(step)).collect();
        let at = names
            .iter()
            .position(|name| *name == "The conformance report")
            .unwrap_or_else(|| panic!("{platform}: the report step"));
        assert_eq!(
            names[at + 1..at + 5],
            [
                "Write the conformance summary",
                "Keep the conformance summary",
                "Keep the conformance summary, pause before the second try",
                "Keep the conformance summary, second try",
            ],
            "{platform}: the four steps follow the report step"
        );
        let evidence = names
            .iter()
            .position(|name| *name == "Keep the result and the evidence")
            .unwrap_or_else(|| panic!("{platform}: the evidence upload"));
        assert!(
            evidence > at + 4,
            "{platform}: the evidence upload comes after"
        );
        let (write, first, pause, second) =
            (&all[at + 1], &all[at + 2], &all[at + 3], &all[at + 4]);
        for (step, label) in [
            (write, "write"),
            (first, "first"),
            (pause, "pause"),
            (second, "second"),
        ] {
            assert!(
                step.lines()
                    .any(|line| line == "        timeout-minutes: 2"),
                "{platform}: the {label} step is limited to 2 minutes"
            );
        }
        assert!(
            write
                .lines()
                .any(|line| line == "        if: ${{ !cancelled() }}"),
            "{platform}: the summary is written unless the run is cancelled"
        );
        assert!(
            write.contains("id: conformance-summary") && write.contains("summarize --result"),
            "{platform}: the write step"
        );
        assert!(
            write.contains("written=false") && write.contains("written=true"),
            "{platform}: the write step says through its output whether it wrote"
        );
        assert!(
            write.contains("::warning") && write.contains("exit 0"),
            "{platform}: no result is a warning and not a failure of this step"
        );
        let out = write
            .lines()
            .find(|line| line.contains("--out"))
            .unwrap_or_else(|| panic!("{platform}: the --out argument"));
        assert!(
            out.contains("SUMMARY_DIRECTORY") && !out.contains("KR_TEST_ARTIFACTS_DIR"),
            "{platform}: the summary goes to its own folder, not the evidence directory: {out}"
        );
        for (step, label) in [(first, "first"), (second, "second")] {
            assert!(
                step.contains(&format!(
                    "name: conformance-summary-{platform}-part-${{{{ matrix.part }}}}"
                )),
                "{platform}: the {label} try's artifact is named by its slot"
            );
            assert!(
                step.contains("path: ${{ runner.temp }}/kr-conformance-summary")
                    && !step.contains("KR_TEST_ARTIFACTS_DIR"),
                "{platform}: the {label} try keeps the summary's folder"
            );
            assert!(
                step.contains("if-no-files-found: error"),
                "{platform}: the {label} try fails where there is no file"
            );
        }
        assert!(
            first.contains(
                "if: ${{ !cancelled() && steps.conformance-summary.outputs.written == 'true' }}"
            ),
            "{platform}: the upload is skipped through the write step's own output"
        );
    }
}

/// KR-REQ-29.01: the Windows job runs the program from a copy for the summary as it does for the
/// report, since a running program there cannot be replaced.
#[test]
fn the_windows_summary_step_runs_a_copy_of_the_program() {
    let workflow = read(".github/workflows/conformance.yml");
    let windows = job(&workflow, "windows");
    let write = steps(&windows)
        .into_iter()
        .find(|step| name_of(step) == "Write the conformance summary")
        .expect("the Windows job writes the summary");
    assert!(
        write.contains("kr-conformance.exe") && write.contains("Copy-Item"),
        "the step copies the program before it runs it"
    );
}
