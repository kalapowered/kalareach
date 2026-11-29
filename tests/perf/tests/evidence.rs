//! Where `scripts/performance.sh` leaves the records of its measurements.
//!
//! The script gives its suites a temporary folder of its own, the run root, which the shell reader
//! makes for it and the script renames to a shorter name, and the suites read the evidence
//! directory through their own reader, which accepts a folder inside that temporary folder and
//! inside `/tmp`. A directory that the caller named under the caller's own temporary folder is
//! outside both, so the suites record under the run root and the script appends what they recorded
//! to the caller's directory before the run root goes. Where no directory is named, the script
//! makes one under the caller's temporary folder and says where it is.
//!
//! These checks run the script with `cargo` standing in for the build and every suite, and with a
//! stand-in for each measurement that records one section through the real record function, which
//! reads the directory through the real reader. The temporary folder ends in a slash, as macOS's
//! does.
//!
//! A run that a time-out or a cancel ends keeps what its measurements had recorded: each record
//! reaches the caller's directory as soon as its measurement ends, and the script's exit trap
//! appends what is left when the script ends of its own accord or by TERM, INT or HUP (the last two
//! by traps of their own: the HUP trap stops a newer bash from ending the script before the exit
//! trap runs, while INT to the child's whole group ran the exit trap on every bash that was
//! measured, trap or none, and only bash 5.3.9 was measured with the INT trap, so the INT case
//! holds the behaviour for an INT to the group and no case holds the INT trap); KILL runs no trap.
//! These checks end a run inside a measurement, by TERM, INT and HUP, which run the trap, and by
//! KILL, which does not, with a stand-in measurement that stops after it has recorded. A check that
//! ends a run signals only the process group that its own child leads: the child starts as the
//! leader of a group of its own and is not reaped before the signal, the number sent to is the one
//! its handle gives (a number above 1 and at most the largest signed number, or the check stops
//! before it sends anything), and the script signals nothing. So no check reaches a process that it
//! did not start, and the checks run wherever the suite runs. Every check starts the script with
//! INT and HUP at their default dispositions, so that it does not depend on what the runner that
//! runs it ignores: a runner can hand its steps those two signals as ignored, and bash cannot trap
//! a signal that was ignored when it started.
//!
//! Unix only: the script is a Unix shell script.

#![cfg(unix)]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::Duration;

/// The variable that makes the stand-in measurement record its section.
const CHILD: &str = "KR_STAND_IN_CHILD";

/// The variable that names a file in which the stand-in measurement writes the temporary folder it
/// was given.
const SEEN: &str = "KR_STAND_IN_SEEN";

/// The stand-in for `cargo`: every build and every suite succeeds at once, and each measurement
/// runs this test program, which records a section. Where `KR_STAND_IN_HOLD` names a folder, the
/// measurement that `KR_STAND_IN_HOLD_AT` counts to stops after it has recorded, while the folder
/// holds a file named `held` (which it makes) and for two minutes at most. Where `KR_STAND_IN_LATE`
/// is set, the last measurement leaves a process behind that records one more section once the
/// measurement's own record has been taken out of the run root, and ends.
const CARGO: &str = r###"#!/bin/sh
case "$*" in
  build*) exit 0 ;;
  *--ignored*)
    echo "the measurement"
    "$KR_STAND_IN_READER" --exact the_stand_in_measurement --nocapture --test-threads=1 || exit 1
    if [ -n "${KR_STAND_IN_HOLD:-}" ]; then
      count=$(( $(cat "$KR_STAND_IN_HOLD/count" 2>/dev/null || echo 0) + 1 ))
      echo "$count" > "$KR_STAND_IN_HOLD/count"
      if [ "$count" = "$KR_STAND_IN_HOLD_AT" ]; then
        : > "$KR_STAND_IN_HOLD/held"
        waited=0
        while [ -e "$KR_STAND_IN_HOLD/held" ] && [ "$waited" -lt 120 ]; do
          sleep 1
          waited=$((waited + 1))
        done
      fi
    fi
    case "$*" in
      *idle_resources_for_twenty_sessions*)
        if [ -n "${KR_STAND_IN_LATE:-}" ]; then
          evidence="$KR_TEST_ARTIFACTS_DIR"
          sh -c 'while [ -e "$1/performance.md" ]; do sleep 0.1; done; printf "## a stand-in measurement\n\n" >> "$1/performance.md"' late "$evidence" > /dev/null 2>&1 &
        fi
        ;;
    esac
    echo "test result: ok. 1 passed; 0 failed; 0 ignored"
    ;;
  *) echo "test result: ok. 3 passed; 0 failed; 0 ignored" ;;
esac
"###;

/// The stand-in measurement: where this program was started by the stand-in `cargo`, it records one
/// section in the evidence directory that its environment names, as a measurement does.
#[test]
fn the_stand_in_measurement() {
    if std::env::var_os(CHILD).is_some() {
        kr_perf::record::report(
            "performance.md",
            "a stand-in measurement",
            &["a figure".to_owned()],
        );
        // Where a check asks, the temporary folder that this measurement was given.
        if let Some(seen) = std::env::var_os(SEEN) {
            std::fs::write(
                seen,
                std::env::var_os("TMPDIR")
                    .unwrap_or_default()
                    .as_encoded_bytes(),
            )
            .expect("the check's file");
        }
    }
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository")
}

/// The script with the stand-in, `temporary` (with a slash at its end) as its temporary folder and
/// `evidence` as the evidence directory, or none.
fn script(temporary: &Path, evidence: Option<&Path>) -> Command {
    let bin = temporary.join("bin");
    std::fs::create_dir_all(&bin).expect("a directory for the stand-in");
    kr_ipc::testing::place_script(&bin.join("cargo"), CARGO);
    // Perl puts INT and HUP back to their defaults and then takes bash's place, so the script keeps
    // the process number and the process group of the child that the check holds.
    let mut command = Command::new("/usr/bin/perl");
    command
        .args([
            "-e",
            r#"$SIG{INT} = "DEFAULT"; $SIG{HUP} = "DEFAULT"; exec @ARGV"#,
            "/bin/bash",
        ])
        .arg(repository().join("scripts/performance.sh"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
        )
        .env("TMPDIR", format!("{}/", temporary.display()))
        .env(
            "KR_STAND_IN_READER",
            std::env::current_exe().expect("this program"),
        )
        .env(CHILD, "1")
        .env_remove("RUNNER_TEMP")
        .env_remove("KR_PERF_PLANT")
        .env_remove("KR_PERF_SETTLE_LOAD")
        .env_remove("KR_TEST_ARTIFACTS_DIR");
    if let Some(evidence) = evidence {
        command.env("KR_TEST_ARTIFACTS_DIR", evidence);
    }
    command
}

/// Runs the script to its end.
fn performance(temporary: &Path, evidence: Option<&Path>) -> Output {
    script(temporary, evidence)
        .output()
        .expect("the script runs")
}

/// The process group that a check signals: the one that its held child leads, whose number is the
/// child's own. A number of 0 or 1 would name this check's own group or every process that it may
/// signal, and one above the largest signed number is not a process group at all, so none of them is
/// sent a signal.
fn group_to_signal(child: u32) -> Result<u32, String> {
    if child > 1 && child <= i32::MAX.unsigned_abs() {
        Ok(child)
    } else {
        Err(format!(
            "the process number {child} is not a group to signal: it has to be above 1 and at most {}",
            i32::MAX
        ))
    }
}

/// The script, started as the leader of a process group of its own, as a runner starts a step, with
/// the measurement that is counted to `at` held after it has recorded.
struct Held {
    child: Child,
    folder: PathBuf,
}

impl Held {
    fn start(temporary: &Path, evidence: &Path, at: u32) -> Held {
        let folder = temporary.join("hold");
        std::fs::create_dir_all(&folder).expect("a folder for the stand-in's marks");
        // To a file, so that nothing waits on a pipe that a process left behind still holds.
        let log = std::fs::File::create(folder.join("log")).expect("a log");
        let child = script(temporary, Some(evidence))
            .env("KR_STAND_IN_HOLD", &folder)
            .env("KR_STAND_IN_HOLD_AT", at.to_string())
            .process_group(0)
            .stdout(log.try_clone().expect("a second handle"))
            .stderr(log)
            .spawn()
            .expect("the script starts");
        Held { child, folder }
    }

    /// Waits until the held measurement has recorded and stopped, and says what the script printed
    /// if it ends first or the wait runs out.
    fn wait_until_held(&mut self) {
        let printed = || std::fs::read_to_string(self.folder.join("log")).unwrap_or_default();
        for _ in 0..600 {
            if self.folder.join("held").exists() {
                return;
            }
            if let Some(status) = self.child.try_wait().expect("polls the script") {
                panic!(
                    "the script ended ({status}) before the measurement was held:\n{}",
                    printed()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "the measurement was not held within a minute:\n{}",
            printed()
        );
    }

    /// Ends the script and everything it started with `signal`, as a runner ends a step that has
    /// timed out or been cancelled, and waits for the script to end.
    fn end_by(mut self, signal: &str) {
        let group = group_to_signal(self.child.id()).unwrap_or_else(|words| panic!("{words}"));
        let sent = Command::new("/bin/bash")
            .args(["-c", r#"kill -s "$0" -- "-$1""#, signal])
            .arg(group.to_string())
            .status()
            .expect("sends the signal");
        assert!(sent.success(), "the signal {signal} was not sent");
        let status = self.child.wait().expect("the script ends");
        assert!(!status.success(), "the script ended well after {signal}");
    }
}

/// A check signals a group only by a number above 1 and at most the largest signed number; any
/// other number stops the check with the guard's own words, before anything is sent. No process
/// starts in this case.
#[test]
fn a_check_signals_only_a_group_number_above_one_and_at_most_the_largest_signed_number() {
    let largest = i32::MAX.unsigned_abs();
    for refused in [0, 1, largest + 1, u32::MAX] {
        let words = group_to_signal(refused)
            .expect_err(&format!("the number {refused} is not a group to signal"));
        assert!(
            words.contains(&refused.to_string()),
            "the guard does not name the number {refused}: {words}"
        );
    }
    for sent in [2, 4242, largest] {
        assert_eq!(group_to_signal(sent), Ok(sent), "the number {sent}");
    }
}

fn sections(record: &Path) -> usize {
    std::fs::read_to_string(record)
        .unwrap_or_default()
        .matches("## a stand-in measurement")
        .count()
}

/// With nothing named, each measurement's record is kept where the script says it is, and the run
/// root is gone.
#[test]
fn records_stand_at_the_place_the_script_prints_when_no_directory_is_named() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let output = performance(temporary.path(), None);
    let words = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{}\n{words}",
        String::from_utf8_lossy(&output.stdout)
    );
    let place = words
        .lines()
        .find_map(|line| {
            line.split_once("this run keeps its evidence in ")
                .map(|(_, place)| place)
        })
        .unwrap_or_else(|| panic!("the script does not say where the records are: {words}"));
    let record = Path::new(place).join("performance.md");
    assert_eq!(sections(&record), 4, "{record:?}");
    let left: Vec<String> = std::fs::read_dir(temporary.path())
        .expect("lists the temporary folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("kr-test-artifacts."))
        .collect();
    assert_eq!(
        left,
        [Path::new(place)
            .file_name()
            .expect("the place has a name")
            .to_string_lossy()
            .into_owned()],
        "the run root is left beside the place of the records"
    );
}

/// A temporary folder that the reader refuses ends the run with the reader's words, before a build
/// or a measurement starts: the run root is made through the reader, which reads the folder as it
/// reads every other one. The caller's directory is named under `/tmp`, which stays a root where the
/// temporary folder is a relative one that no root holds.
#[test]
fn a_temporary_folder_the_reader_refuses_ends_the_run_with_the_readers_words() {
    let temporary = tempfile::tempdir_in("/tmp").expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let output = script(temporary.path(), Some(&evidence))
        .env("TMPDIR", "a-folder-the-reader-refuses")
        .output()
        .expect("the script runs");
    let words = String::from_utf8_lossy(&output.stderr);
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{printed}\n{words}");
    assert!(
        words.contains("kr-artifacts: no directory of this run's own can be made for its evidence")
            && words.contains("a-folder-the-reader-refuses"),
        "the script does not end with the reader's words: {words}"
    );
    assert!(
        !printed.contains("building the release profile"),
        "the run went on past the refusal: {printed}"
    );
}

/// A temporary folder with a line feed in its name ends the run with one line of the script's own,
/// before a build or a measurement starts. The reader makes the run root there and prints it with a
/// line feed in it, and the script takes the run root from what the reader printed, after its last
/// line feed: that would be a path that the reader did not make (`b/kr-test-artifacts.XXXXXX` for
/// `a<LF>b`), which the script would then remove and make others by. The script's line names the
/// temporary folder quoted, so that the line feed shows, and none of the reader's lines is printed:
/// the one that says the run keeps its evidence in the directory it made would be false, since the
/// run stops and keeps nothing there, and the caller named its own directory. The script starts with
/// its current folder inside the case's own temporary folder.
#[test]
fn a_temporary_folder_with_a_line_feed_in_its_name_ends_the_run_with_one_line_of_the_scripts_own() {
    let temporary = tempfile::tempdir_in("/tmp").expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let folder = temporary.path().join("a\nb");
    std::fs::create_dir_all(&folder).expect("a folder with a line feed in its name");
    let output = script(temporary.path(), Some(&evidence))
        .env("TMPDIR", &folder)
        .current_dir(temporary.path())
        .output()
        .expect("the script runs");
    let words = String::from_utf8_lossy(&output.stderr);
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        !printed.contains("building the release profile"),
        "the run went on past a run root with a line feed in it: {printed}\n{words}"
    );
    assert!(!output.status.success(), "{printed}\n{words}");
    assert!(
        !words.contains("is not set") && !words.contains("keeps its evidence in"),
        "the script prints the reader's line about the evidence directory, which is false here: {words}"
    );
    assert!(
        words.lines().count() == 1
            && words.contains("performance: the temporary folder $'")
            && words.contains("a\\nb'")
            && words.contains("holds a line feed"),
        "the script does not end with one line of its own that shows the line feed: {words}"
    );
}

/// The reader says, where its variable is not set, that the run keeps its evidence in the directory it
/// made. The script reads it with the variable not set to make the run root, so that line would name
/// the run root as the evidence's place, and would say that a variable is not set that the run did
/// name. The script keeps that line out of its output: a run that names its directory prints none,
/// and a run that names none prints the one line that names the directory of its records.
#[test]
fn the_run_root_is_made_without_the_readers_line_about_the_evidence_directory() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let named = performance(temporary.path(), Some(&evidence));
    let words = String::from_utf8_lossy(&named.stderr);
    assert!(
        named.status.success(),
        "{}\n{words}",
        String::from_utf8_lossy(&named.stdout)
    );
    assert!(
        !words.contains("is not set"),
        "the script says that the variable is not set, where the run named it: {words}"
    );
    let unnamed = performance(temporary.path(), None);
    let words = String::from_utf8_lossy(&unnamed.stderr);
    assert!(
        unnamed.status.success(),
        "{}\n{words}",
        String::from_utf8_lossy(&unnamed.stdout)
    );
    let places: Vec<&str> = words
        .lines()
        .filter_map(|line| {
            line.split_once("this run keeps its evidence in ")
                .map(|(_, place)| place)
        })
        .collect();
    assert_eq!(
        places.len(),
        1,
        "the script says once where the evidence is: {words}"
    );
    assert_eq!(
        sections(&Path::new(places[0]).join("performance.md")),
        4,
        "the place that the script says is the place of the records: {words}"
    );
}

/// The suites are given a run root whose name is short. A Unix socket path is limited to 103 bytes on
/// macOS, where the temporary folder is 57 bytes once it is resolved (`/private/var/folders/...`)
/// and a host that a suite makes below the run root adds 32 for the longest endpoint the suites use
/// (`/kr-<8 characters>/r/<8 characters>/w20.sock`): the reader's own name for a directory, 24
/// bytes, left no room for the endpoint of a twentieth session, and not for the first one's. A name
/// of 14 bytes is the longest that fits the twentieth's, and this holds it to 12.
#[test]
fn the_suites_are_given_a_run_root_with_a_short_name_below_the_callers_temporary_folder() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let seen = temporary.path().join("seen");
    let output = script(temporary.path(), None)
        .env(SEEN, &seen)
        .output()
        .expect("the script runs");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let given = PathBuf::from(std::fs::read_to_string(&seen).expect("the measurement says it"));
    let name = given.file_name().expect("a name").to_string_lossy();
    assert_eq!(
        given.parent(),
        Some(temporary.path().canonicalize().expect("resolves").as_path()),
        "the suites' temporary folder {given:?} is not directly below the caller's"
    );
    assert!(
        name.starts_with("kr-") && name.len() <= 12,
        "the suites' temporary folder {given:?} has a name of {} bytes, which is more than 12",
        name.len()
    );
}

/// A directory that the caller named under the caller's temporary folder, with a section in it
/// already, gets the sections of the measurements after it.
#[test]
fn records_are_appended_to_a_directory_named_under_the_callers_temporary_folder() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    std::fs::write(evidence.join("performance.md"), "## an earlier section\n\n").expect("a record");
    let output = performance(temporary.path(), Some(&evidence));
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let record = evidence.join("performance.md");
    let text = std::fs::read_to_string(&record).expect("the record");
    assert!(text.starts_with("## an earlier section"), "{text}");
    assert_eq!(sections(&record), 4, "{text}");
}

/// A run that TERM cuts in the middle of a measurement keeps what that measurement had recorded:
/// the exit trap appends it to the caller's directory.
#[test]
fn a_run_ended_by_a_signal_inside_a_measurement_keeps_what_the_measurement_recorded() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let mut run = Held::start(temporary.path(), &evidence, 1);
    run.wait_until_held();
    run.end_by("TERM");
    assert_eq!(
        sections(&evidence.join("performance.md")),
        1,
        "the section that the first measurement recorded is in the caller's directory"
    );
}

/// A run that INT cuts in the middle of a measurement keeps what that measurement had recorded,
/// whatever the shell does with the signal where the script has no trap of its own for it. It
/// signals only the process group that its own child leads, so it runs wherever the suite runs.
#[test]
fn a_run_ended_by_int_inside_a_measurement_keeps_what_the_measurement_recorded() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let mut run = Held::start(temporary.path(), &evidence, 1);
    run.wait_until_held();
    run.end_by("INT");
    assert_eq!(
        sections(&evidence.join("performance.md")),
        1,
        "the section that the first measurement recorded is in the caller's directory"
    );
}

/// The same for HUP, which a newer bash can answer by ending the script before its exit trap runs.
#[test]
fn a_run_ended_by_hup_inside_a_measurement_keeps_what_the_measurement_recorded() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let mut run = Held::start(temporary.path(), &evidence, 1);
    run.wait_until_held();
    run.end_by("HUP");
    assert_eq!(
        sections(&evidence.join("performance.md")),
        1,
        "the section that the first measurement recorded is in the caller's directory"
    );
}

/// The record of a measurement that has ended stands in the caller's directory before the next
/// measurement starts, so a run that is killed, which runs no trap, still has it.
#[test]
fn a_run_killed_inside_its_second_measurement_has_the_record_of_the_first() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let mut run = Held::start(temporary.path(), &evidence, 2);
    run.wait_until_held();
    run.end_by("KILL");
    assert_eq!(
        sections(&evidence.join("performance.md")),
        1,
        "the section that the first measurement recorded is in the caller's directory, and the \
         second measurement's, which was still in the run root, is not"
    );
}

/// A record that a process of the run makes after its measurement ended, and that is still in the run
/// root when the survivor check ends, is kept before the run root goes.
#[test]
fn a_record_made_after_its_measurement_ended_is_kept_when_the_run_ends() {
    let temporary = tempfile::tempdir().expect("a temporary folder");
    let evidence = temporary.path().join("evidence");
    std::fs::create_dir_all(&evidence).expect("the named directory");
    let output = script(temporary.path(), Some(&evidence))
        .env("KR_STAND_IN_LATE", "1")
        .output()
        .expect("the script runs");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        sections(&evidence.join("performance.md")),
        5,
        "the four measurements' sections and the late one are in the caller's directory"
    );
}
