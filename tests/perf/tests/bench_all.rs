//! `scripts/bench-all.sh`'s steps and guards, run with stand-ins for every program that measures.
//!
//! The script takes each figure by running a suite and reading what the suite wrote and printed, so
//! these checks give it a private `PATH` of stand-in `cargo` and `pnpm` programs and a stand-in
//! reader of other work, each answering from files the case writes, and read what the script printed
//! and what it recorded. Nothing here measures anything.
//!
//! Unix only: the script is a Unix shell script.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The reader of other work. It prints the reading the case names, once the stop file it is given
/// exists when it is asked to read through a step.
const WATCH: &str = r#"#!/bin/sh
reading=$(cat "$STAND_IN_STATE/reading" 2>/dev/null || echo "0.20 0.10 0.05 threads")
until=""; ready=""
while [ $# -gt 0 ]; do
  case "$1" in --until) until=$2; shift ;; --ready) ready=$2; shift ;; esac
  shift
done
[ -z "$ready" ] || : > "$ready"
if [ -n "$until" ]; then
  while [ ! -e "$until" ]; do sleep 0.05; done
fi
echo "$reading"
"#;

/// What a suite does when the script runs it: it marks that it ran, appends the record sections the
/// case wrote for its step, prints what the case wrote for its step (or one passing test), and
/// exits as the case says. `$step` is named by the caller of this body.
const SUITE: &str = r#"
touch "$STAND_IN_STATE/ran-$step"
for f in "$STAND_IN_STATE"/rec-"$step".*; do
  [ -f "$f" ] && cat "$f" >> "$KR_TEST_ARTIFACTS_DIR/${f##*/rec-$step.}"
done
if [ -f "$STAND_IN_STATE/out-$step" ]; then cat "$STAND_IN_STATE/out-$step"
else echo "test result: ok. 1 passed; 0 failed; 0 ignored"; fi
exit "$(cat "$STAND_IN_STATE/exit-$step" 2>/dev/null || echo 0)"
"#;

fn cargo() -> String {
    format!(
        r#"#!/bin/sh
echo "$*" >> "$STAND_IN_STATE/calls"
case "$*" in
  *--message-format=json*) echo "{{\"executable\":\"$STAND_IN_BIN/kr-perf-watch\"}}"; exit 0 ;;
  build*|*--no-run*) [ -e "$STAND_IN_STATE/build-fails" ] && exit 1; exit 0 ;;
esac
case "$*" in
  *network_reconnect_time*) step=reconnect_real ;;
  *kr-term*) step=terminal ;;
  *kr-client*) step=reconnect ;;
  *) step=other ;;
esac
{SUITE}"#
    )
}

fn pnpm() -> String {
    format!(
        r#"#!/bin/sh
echo "pnpm $* harness=${{KR_COMPANION_HARNESS:-}} prebuilt=${{KR_E2E_PREBUILT:-}}" >> "$STAND_IN_STATE/calls"
case "$*" in
  *vitest*) step=companion ;;
  *e2e*) step=companion_e2e ;;
  *) exit 0 ;;
esac
{SUITE}"#
    )
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository")
}

/// One case's private machine: a copy of the script in a checkout of its own, the stand-ins, and the
/// folder the stand-ins answer from.
struct Case {
    directory: tempfile::TempDir,
}

/// What one run of the script did.
struct Run {
    status: Option<i32>,
    printed: String,
    record: String,
}

impl Case {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let root = directory.path().join("checkout");
        for each in ["checkout/scripts/lib", "state", "bin", "tmp"] {
            std::fs::create_dir_all(directory.path().join(each)).expect("a directory");
        }
        for file in ["scripts/bench-all.sh", "scripts/lib/artifacts-dir.sh"] {
            std::fs::copy(repository().join(file), root.join(file)).expect("a script");
        }
        let bin = directory.path().join("bin");
        for (name, body) in [
            ("cargo", cargo()),
            ("pnpm", pnpm()),
            ("kr-perf-watch", WATCH.to_owned()),
        ] {
            kr_ipc::testing::place_script(&bin.join(name), &body);
        }
        Case { directory }
    }

    fn state(&self) -> PathBuf {
        self.directory.path().join("state")
    }

    /// Writes a file the stand-ins read.
    fn give(&self, name: &str, text: &str) {
        std::fs::write(self.state().join(name), text).expect("a state file");
    }

    /// Whether the stand-in suite of `step` ran.
    fn ran(&self, step: &str) -> bool {
        self.state().join(format!("ran-{step}")).exists()
    }

    /// Everything the stand-ins were asked to do, one call a line.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.state().join("calls")).unwrap_or_default()
    }

    fn run(&self, arguments: &[&str]) -> Run {
        let evidence = self.directory.path().join("tmp/evidence");
        let output = Command::new("/bin/bash")
            .arg(self.directory.path().join("checkout/scripts/bench-all.sh"))
            .args(arguments)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.directory.path().join("bin").display()
                ),
            )
            .env("TMPDIR", self.directory.path().join("tmp"))
            .env("KR_TEST_ARTIFACTS_DIR", &evidence)
            .env("STAND_IN_STATE", self.state())
            .env("STAND_IN_BIN", self.directory.path().join("bin"))
            .stdin(std::process::Stdio::null())
            .output()
            .expect("the script runs");
        Run {
            status: output.status.code(),
            printed: format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            record: std::fs::read_to_string(evidence.join("bench-all.md")).unwrap_or_default(),
        }
    }
}

/// A record section a passing terminal measurement leaves.
const TERMINAL_RECORD: &str = "## KR-PERF-007 terminal output\n\n  verdict           met\n\n";

const BUSY: &str = "2.50 1.00 0.05 threads";

// B11: a settle that fails starts no measurement.

#[test]
fn a_busy_settle_under_the_reference_host_starts_no_measurement() {
    let case = Case::new();
    case.give("reading", BUSY);
    case.give("rec-terminal.kr-term-output-handling.md", TERMINAL_RECORD);
    let run = case.run(&["--reference-host", "--only", "terminal"]);
    assert!(
        !case.ran("terminal"),
        "the measured command started on a busy host"
    );
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.printed.contains("the step did not start: other work did not stay under 1.0 processors' worth for ten minutes"),
        "{}",
        run.printed
    );
    assert!(
        run.record.contains("step terminal  exit 125"),
        "{}",
        run.record
    );
    assert!(
        run.record
            .contains("outcome           not met: terminal exit 125; the step did not start:"),
        "{}",
        run.record
    );
    assert!(
        run.record.contains("reference figure  no"),
        "{}",
        run.record
    );
}

#[test]
fn an_unread_settle_under_the_reference_host_starts_no_measurement() {
    let case = Case::new();
    case.give("reading", "unread: the reader failed");
    let run = case.run(&["--reference-host", "--only", "terminal"]);
    assert!(
        !case.ran("terminal"),
        "the measured command started on an unread host"
    );
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record.contains("step terminal  exit 125"),
        "{}",
        run.record
    );
}

#[test]
fn a_quiet_settle_under_the_reference_host_starts_the_measurement() {
    let case = Case::new();
    case.give("rec-terminal.kr-term-output-handling.md", TERMINAL_RECORD);
    let run = case.run(&["--reference-host", "--only", "terminal"]);
    assert!(case.ran("terminal"), "{}", run.printed);
    assert!(
        !run.printed.contains("the step did not start"),
        "{}",
        run.printed
    );
}

#[test]
fn a_busy_settle_without_the_reference_host_still_measures() {
    let case = Case::new();
    case.give("reading", BUSY);
    case.give("rec-terminal.kr-term-output-handling.md", TERMINAL_RECORD);
    let run = case.run(&["--only", "terminal"]);
    assert!(case.ran("terminal"), "{}", run.printed);
    assert!(
        !run.printed.contains("the step did not start"),
        "{}",
        run.printed
    );
    assert!(!case.calls().is_empty());
}

// B2: a reconnect to a real daemon is a step of its own.

const RECONNECT_MET: &str = "## KR-PERF-006 reconnect to a real daemon\n\n  verdict           no measured shortfall, and the target is met on this host\n\n";
const RECONNECT_MISSED: &str = "## KR-PERF-006 reconnect to a real daemon\n\n  verdict           no measured shortfall, and the target is not met on this host\n\n";
const ONE_FAILED: &str =
    "the budget assertion\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";

#[test]
fn the_reconnect_case_runs_alone_and_its_record_is_read() {
    let case = Case::new();
    case.give(
        "rec-reconnect_real.kr-controller-reconnect.md",
        RECONNECT_MET,
    );
    let run = case.run(&["--only", "reconnect_real"]);
    assert_eq!(run.status, Some(0), "{}", run.printed);
    assert!(case.ran("reconnect_real") && !case.ran("terminal"));
    assert_eq!(
        case.calls().matches("network_reconnect_time").count(),
        2,
        "the build and the run"
    );
    assert!(
        run.record.contains("step reconnect_real  exit 0"),
        "{}",
        run.record
    );
    assert!(
        run.record
            .contains("outcome           every step that measured it met its target"),
        "{}",
        run.record
    );
}

#[test]
fn a_reconnect_log_with_no_result_line_is_no_run() {
    let case = Case::new();
    case.give(
        "rec-reconnect_real.kr-controller-reconnect.md",
        RECONNECT_MET,
    );
    case.give("out-reconnect_real", "nothing ran\n");
    let run = case.run(&["--only", "reconnect_real"]);
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record.contains("the reconnect case did not run"),
        "{}",
        run.record
    );
}

#[test]
fn a_reconnect_log_that_counts_two_tests_is_no_run() {
    let case = Case::new();
    case.give(
        "rec-reconnect_real.kr-controller-reconnect.md",
        RECONNECT_MET,
    );
    case.give(
        "out-reconnect_real",
        "test result: ok. 2 passed; 0 failed; 0 ignored\n",
    );
    let run = case.run(&["--only", "reconnect_real"]);
    assert!(
        run.record.contains("the reconnect case did not run"),
        "{}",
        run.record
    );
}

#[test]
fn a_reconnect_miss_that_failed_its_assertion_is_a_miss_and_not_a_missing_run() {
    let case = Case::new();
    case.give(
        "rec-reconnect_real.kr-controller-reconnect.md",
        RECONNECT_MISSED,
    );
    case.give("out-reconnect_real", ONE_FAILED);
    case.give("exit-reconnect_real", "101");
    let run = case.run(&["--only", "reconnect_real"]);
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record.contains("step reconnect_real  exit 101"),
        "{}",
        run.record
    );
    assert!(
        run.record
            .contains("KR-PERF-006's record says the target was missed:"),
        "{}",
        run.record
    );
    assert!(!run.record.contains("did not run"), "{}", run.record);
}

#[test]
fn the_other_steps_neither_build_nor_run_the_reconnect_case() {
    let case = Case::new();
    case.give("rec-terminal.kr-term-output-handling.md", TERMINAL_RECORD);
    case.run(&["--only", "terminal"]);
    assert!(
        !case.calls().contains("network_reconnect_time"),
        "{}",
        case.calls()
    );
}

// B1: the companion's responsiveness on both engines is a step of its own.

/// The line the spec prints for an engine, as a reporter may print it: indented, with colour.
fn engine_line(engine: &str, verdict: &str) -> String {
    format!(
        "  \u{1b}[32mKR-PERF-008 key to the second frame after it ({engine}): median 14.0 ms = 0.9 frame periods of 16.7 ms with 8 nodes a frame streaming over 4000, p95 15.0 ms, 1.10x the same keys with a short history and no stream ({verdict}); linux, x86_64, a processor, 8 logical processors, 16384 MiB\u{1b}[0m\n"
    )
}

fn e2e(case: &Case, text: &str) -> Run {
    case.give("out-companion_e2e", text);
    case.run(&["--only", "companion_e2e"])
}

#[test]
fn both_engines_met_is_a_figure_with_no_problem() {
    let case = Case::new();
    let run = e2e(
        &case,
        &(engine_line("chromium", "met") + &engine_line("webkit", "met")),
    );
    assert_eq!(run.status, Some(0), "{}", run.printed);
    assert!(
        run.record
            .contains("## KR-PERF-008 the companion's responsiveness"),
        "{}",
        run.record
    );
    assert!(
        run.record.contains("(chromium): median") && run.record.contains("(webkit): median"),
        "{}",
        run.record
    );
    assert!(!run.record.contains('\u{1b}'), "colour stays in the record");
    assert!(
        run.record.contains("step companion_e2e  exit 0"),
        "{}",
        run.record
    );
    assert!(
        run.record
            .contains("outcome           every step that measured it met its target"),
        "{}",
        run.record
    );
}

#[test]
fn an_engine_with_no_line_has_no_figure() {
    let case = Case::new();
    let run = e2e(&case, &engine_line("chromium", "met"));
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record
            .contains("KR-PERF-008 recorded no figure for webkit"),
        "{}",
        run.record
    );
    assert!(
        !run.record.contains("recorded no figure for chromium"),
        "{}",
        run.record
    );
}

#[test]
fn a_line_with_no_recognised_verdict_is_named() {
    let case = Case::new();
    let run = e2e(
        &case,
        &(engine_line("chromium", "maybe") + &engine_line("webkit", "met")),
    );
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record
            .contains("KR-PERF-008 gave no recognised verdict for chromium"),
        "{}",
        run.record
    );
}

#[test]
fn a_line_with_both_verdicts_or_a_duplicate_line_is_no_recognised_verdict() {
    let case = Case::new();
    let both = engine_line("chromium", "met").replace("(met);", "(met); (missed);");
    let run = e2e(&case, &(both + &engine_line("webkit", "met")));
    assert!(
        run.record
            .contains("gave no recognised verdict for chromium"),
        "{}",
        run.record
    );
    let case = Case::new();
    let twice = engine_line("chromium", "met")
        + &engine_line("chromium", "met")
        + &engine_line("webkit", "met");
    let run = e2e(&case, &twice);
    assert!(
        run.record
            .contains("gave no recognised verdict for chromium"),
        "{}",
        run.record
    );
}

#[test]
fn a_missed_line_is_a_missed_target_though_the_spec_exits_zero() {
    let case = Case::new();
    let run = e2e(
        &case,
        &(engine_line("chromium", "met") + &engine_line("webkit", "missed")),
    );
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record.contains("step companion_e2e  exit 0"),
        "{}",
        run.record
    );
    assert!(run.record.contains("KR-PERF-008's record says the target was missed: KR-PERF-008 key to the second frame after it (webkit)"), "{}", run.record);
}

#[test]
fn no_line_at_all_is_no_figure_and_names_no_engine() {
    let case = Case::new();
    let run = e2e(&case, "Running 2 tests\n  2 passed\n");
    assert_eq!(run.status, Some(1), "{}", run.printed);
    assert!(
        run.record.contains("KR-PERF-008 recorded no figure"),
        "{}",
        run.record
    );
    assert!(
        !run.record.contains("recorded no figure for"),
        "{}",
        run.record
    );
}

#[test]
fn the_bundles_are_built_before_the_step_and_the_step_reads_them_as_built() {
    let case = Case::new();
    e2e(
        &case,
        &(engine_line("chromium", "met") + &engine_line("webkit", "met")),
    );
    let calls = case.calls();
    assert!(calls.contains("exec vite build harness=1"), "{calls}");
    assert!(calls.contains("exec vite build harness=0"), "{calls}");
    assert!(
        calls.contains("e2e e2e/performance.spec.ts harness= prebuilt=1"),
        "{calls}"
    );
    let build = calls.find("vite build").expect("a build");
    let step = calls.find("e2e/performance.spec.ts").expect("the step");
    assert!(build < step, "the builds come before the step");
}

#[test]
fn the_other_steps_neither_build_the_bundles_nor_run_the_spec() {
    let case = Case::new();
    case.give("out-companion", "KR-PERF-008 something (met)\n");
    case.run(&["--only", "companion"]);
    let calls = case.calls();
    assert!(
        !calls.contains("vite build") && !calls.contains("performance.spec.ts"),
        "{calls}"
    );
}

// B9: an offline run of the descriptions benchmark never removes or fetches a model file.

/// What a run of `scripts/bench-descriptions.sh` did, on a cache the case set up.
struct Descriptions {
    directory: tempfile::TempDir,
}

/// The five bytes `hello`, and their digest.
const WEIGHTS_DIGEST: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

impl Descriptions {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        for each in ["checkout/scripts", "bin", "cache", "target/release", "tmp"] {
            std::fs::create_dir_all(directory.path().join(each)).expect("a directory");
        }
        std::fs::copy(
            repository().join("scripts/bench-descriptions.sh"),
            directory
                .path()
                .join("checkout/scripts/bench-descriptions.sh"),
        )
        .expect("the script");
        let bin = directory.path().join("bin");
        // The three programs that remove or fetch a file only record what they were asked, and never do it.
        for name in ["rm", "curl", "mv"] {
            kr_ipc::testing::place_script(
                &bin.join(name),
                format!("#!/bin/sh\necho \"{name} $*\" >> \"$STAND_IN_STATE/removals\"\n"),
            );
        }
        kr_ipc::testing::place_script(&bin.join("cargo"), "#!/bin/sh\nexit 0\n");
        let release = directory.path().join("target/release");
        kr_ipc::testing::place_script(
            &release.join("kr-describe-bench"),
            format!(
                "#!/bin/sh\ncase \"$*\" in *--manifest*) printf 'w.gguf\\thttps://example.invalid/w\\t5\\t{WEIGHTS_DIGEST}\\n' ;; esac\nexit 0\n"
            ),
        );
        kr_ipc::testing::place_script(
            &release.join("kr-describe-inference"),
            "#!/bin/sh\nexit 0\n",
        );
        Descriptions { directory }
    }

    fn weights(&self) -> PathBuf {
        self.directory.path().join("cache/w.gguf")
    }

    fn removals(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("removals")).unwrap_or_default()
    }

    fn run(&self, offline: bool) -> (Option<i32>, String) {
        let mut command = Command::new("/bin/bash");
        command
            .arg(
                self.directory
                    .path()
                    .join("checkout/scripts/bench-descriptions.sh"),
            )
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.directory.path().join("bin").display()
                ),
            )
            .env("KR_DESCRIBE_CACHE", self.directory.path().join("cache"))
            .env("CARGO_TARGET_DIR", self.directory.path().join("target"))
            .env("STAND_IN_STATE", self.directory.path())
            .env_remove("KR_DESCRIBE_OFFLINE")
            .stdin(std::process::Stdio::null());
        if offline {
            command.env("KR_DESCRIBE_OFFLINE", "1");
        }
        let output = command.output().expect("the script runs");
        (
            output.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
    }

    fn partial_exists(&self) -> bool {
        self.directory.path().join("cache/w.gguf.partial").exists()
    }
}

const OFFLINE_REFUSAL: &str = "w.gguf: not held and verified, and this run is offline";

#[test]
fn an_offline_run_refuses_a_corrupt_copy_of_the_right_size_and_leaves_it() {
    let case = Descriptions::new();
    std::fs::write(case.weights(), "HELLO").expect("a copy");
    let (status, printed) = case.run(true);
    assert_eq!(status, Some(2), "{printed}");
    assert!(printed.contains(OFFLINE_REFUSAL), "{printed}");
    assert_eq!(
        std::fs::read_to_string(case.weights()).expect("the copy"),
        "HELLO"
    );
    assert_eq!(case.removals(), "", "nothing was removed, fetched or moved");
}

#[test]
fn an_offline_run_refuses_a_copy_of_the_wrong_size_and_leaves_it() {
    let case = Descriptions::new();
    std::fs::write(case.weights(), "hi").expect("a copy");
    let (status, printed) = case.run(true);
    assert_eq!(status, Some(2), "{printed}");
    assert!(printed.contains(OFFLINE_REFUSAL), "{printed}");
    assert_eq!(
        std::fs::read_to_string(case.weights()).expect("the copy"),
        "hi"
    );
    assert!(!case.partial_exists());
    assert_eq!(case.removals(), "", "nothing was removed, fetched or moved");
}

#[test]
fn an_offline_run_refuses_a_missing_file_and_makes_nothing() {
    let case = Descriptions::new();
    let (status, printed) = case.run(true);
    assert_eq!(status, Some(2), "{printed}");
    assert!(printed.contains(OFFLINE_REFUSAL), "{printed}");
    assert!(!case.weights().exists() && !case.partial_exists());
    assert_eq!(case.removals(), "", "nothing was removed, fetched or moved");
}

#[test]
fn an_offline_run_goes_on_with_a_verified_copy() {
    let case = Descriptions::new();
    std::fs::write(case.weights(), "hello").expect("a copy");
    let (status, printed) = case.run(true);
    assert_eq!(status, Some(0), "{printed}");
    assert!(
        printed.contains("w.gguf: already held and verified (5 bytes)"),
        "{printed}"
    );
    assert_eq!(case.removals(), "");
}

#[test]
fn a_run_that_is_not_offline_still_fetches_a_corrupt_copy() {
    let case = Descriptions::new();
    std::fs::write(case.weights(), "HELLO").expect("a copy");
    let (_, printed) = case.run(false);
    assert!(printed.contains("cached copy does not match"), "{printed}");
    assert!(
        case.removals().contains("curl "),
        "the stand-in fetch was asked for: {}",
        case.removals()
    );
}

// The stress step runs its one measurement. The file also holds cases that signal a process and run
// only in a process namespace of their own, so a bare `--ignored` would start them in the window.

#[test]
fn the_stress_step_runs_its_one_measurement_by_name() {
    let case = Case::new();
    // The stress step builds the plugin fixtures first; the stand-in checkout has no such script.
    std::fs::write(
        case.directory
            .path()
            .join("checkout/scripts/build-plugin-fixtures.sh"),
        "exit 0\n",
    )
    .expect("a stand-in script");
    let run = case.run(&["--only", "stress"]);
    let calls = case.calls();
    let runs: Vec<&str> = calls
        .lines()
        .filter(|line| line.contains("--test stress") && line.contains("--ignored"))
        .collect();
    assert_eq!(runs.len(), 1, "{calls}\n{}", run.printed);
    assert!(
        runs[0].ends_with("--ignored --exact fifty_sessions_with_sustained_output --nocapture"),
        "{calls}\n{}",
        run.printed
    );
}
