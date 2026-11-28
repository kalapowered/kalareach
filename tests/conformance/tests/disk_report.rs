//! The disk report's script signals no process whose number it holds: its sampler ends by a stop
//! file that it reads, and the read of the kernel's log carries its own limit.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/disk-report.sh")
}

/// Runs `body` in a shell that has sourced the disk report's functions, with the report's state
/// under `state`, and returns what it printed and whether it exited 0.
fn in_shell(state: &Path, body: &str) -> (String, bool) {
    let file = state.join("case.sh");
    // A case that fails part of the way still ends its sampler and the decoy it started.
    std::fs::write(
        &file,
        format!(
            "source \"$1\" test label\n\
             end_case() {{ stop_sampler > /dev/null 2>&1; [ -z \"${{decoy:-}}\" ] || kill \"$decoy\" 2> /dev/null; }}\n\
             trap end_case EXIT\n{body}\n"
        ),
    )
    .expect("a script");
    let output = Command::new("bash")
        .arg(&file)
        .arg(script())
        .env("RUNNER_TEMP", state)
        .output()
        .expect("bash runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (text, output.status.success())
}

/// A process whose command line carries the sampler's name, as another process does that comes to
/// hold a number the script stored, and a check that it was not signalled.
const DECOY: &str = "bash -c 'sleep 60' kr-disk-sampler > /dev/null 2>&1 &\ndecoy=$!\n";
const DECOY_LIVES: &str = "kill -0 \"$decoy\" || { echo 'the decoy was signalled'; exit 1; }\n\
    kill \"$decoy\"\nwait \"$decoy\" 2> /dev/null\necho done\n";

#[test]
fn the_sampler_ends_by_its_stop_file_and_a_process_that_holds_its_old_number_is_not_signalled() {
    let state = tempfile::tempdir().expect("a state directory");
    let body = format!(
        "mkdir -p \"$state\"\n: > \"$samples\"\ninterval=0.2\nstart_sampler\n{DECOY}\
         echo \"$decoy\" > \"$state/sampler.pid\"\n\
         for _ in $(seq 1 50); do grep -q '^S ' \"$samples\" && break; sleep 0.1; done\n\
         grep -q '^S ' \"$samples\" || {{ echo 'no sample'; exit 1; }}\n\
         stop_sampler\n\
         grep -q \"^E [0-9]* $(cat \"$tokenfile\")\\$\" \"$samples\" || {{ echo 'the sampler did not end'; exit 1; }}\n\
         size=$(wc -c < \"$samples\")\nsleep 1\n\
         [ \"$(wc -c < \"$samples\")\" = \"$size\" ] || {{ echo 'it kept sampling'; exit 1; }}\n\
         {DECOY_LIVES}"
    );
    let (text, ok) = in_shell(state.path(), &body);
    assert!(ok && text.lines().any(|line| line == "done"), "{text}");
}

#[test]
fn a_stop_file_that_holds_another_token_does_not_stop_the_sampler() {
    let state = tempfile::tempdir().expect("a state directory");
    let body = "mkdir -p \"$state\"\n: > \"$samples\"\ninterval=0.2\n\
         echo another-token > \"$stopfile\"\nstart_sampler\nsleep 1.5\n\
         grep -q '^E ' \"$samples\" && { echo 'it ended on another token'; exit 1; }\n\
         stop_sampler\n\
         grep -q \"^E [0-9]* $(cat \"$tokenfile\")\\$\" \"$samples\" || { echo 'it did not end on its own'; exit 1; }\n\
         echo done";
    let (text, ok) = in_shell(state.path(), body);
    assert!(ok && text.lines().any(|line| line == "done"), "{text}");
}

// A scheduling case: it relies on the sampler not waking in the few milliseconds before the
// script reads the samples, and passes with the token rule removed on the rare run that does.
#[test]
fn a_last_line_that_an_earlier_sampler_writes_late_does_not_end_the_wait_for_the_current_one() {
    let state = tempfile::tempdir().expect("a state directory");
    let body = "mkdir -p \"$state\"\n: > \"$samples\"\ninterval=1\nstart_sampler\n\
         printf 'E 1 an-earlier-token\\n' >> \"$samples\"\n\
         stop_sampler\n\
         awk -v t=\"$(cat \"$tokenfile\")\" '$1 == \"E\" && $3 == t { f = 1 } END { exit !f }' \"$samples\" \
         || { echo 'it did not wait for its own sampler'; exit 1; }\n\
         echo done";
    let (text, ok) = in_shell(state.path(), body);
    assert!(ok && text.lines().any(|line| line == "done"), "{text}");
}

#[test]
fn a_case_that_fails_after_it_started_the_sampler_still_ends_it() {
    let state = tempfile::tempdir().expect("a state directory");
    let body = "mkdir -p \"$state\"\n: > \"$samples\"\ninterval=0.2\nstart_sampler\n\
         echo \"$state\" > \"$RUNNER_TEMP/where\"\nexit 1";
    let (_, ok) = in_shell(state.path(), body);
    assert!(!ok, "the case failed on purpose");
    let sampler = std::fs::read_to_string(state.path().join("where")).expect("the state path");
    let sampler = Path::new(sampler.trim());
    // Whatever the outcome, the sampler is told to end by the script's own stop file.
    let token = std::fs::read_to_string(sampler.join("sampler.token")).expect("a token");
    std::fs::write(sampler.join("sampler.stop"), &token).expect("the stop file");
    let samples = std::fs::read_to_string(sampler.join("samples")).expect("the samples");
    assert!(
        samples
            .lines()
            .any(|line| line.starts_with("E ") && line.ends_with(token.trim())),
        "the sampler was left running: {samples}"
    );
}

// A scheduling case: it holds that a read that does not end is ended by its own alarm well before
// a sleep of thirty seconds would end, and it depends on the machine's timing.
#[test]
fn a_read_that_ends_at_once_signals_nothing_and_one_that_does_not_end_is_ended_by_its_own_alarm() {
    let state = tempfile::tempdir().expect("a state directory");
    let body = format!(
        "mkdir -p \"$state\"\n{DECOY}out=\"$state/out\"\n\
         alarmed 5 \"$out\" -- echo read\n[ \"$?\" -eq 0 ] || {{ echo 'status'; exit 1; }}\n\
         grep -q read \"$out\" || {{ echo 'no output'; exit 1; }}\n\
         began=$(date +%s)\nalarmed 1 \"$out\" -- sleep 30\nstatus=$?\n\
         [ \"$status\" -eq 142 ] || {{ echo \"status $status\"; exit 1; }}\n\
         [ \"$(( $(date +%s) - began ))\" -lt 10 ] || {{ echo 'it took too long'; exit 1; }}\n\
         {DECOY_LIVES}"
    );
    let (text, ok) = in_shell(state.path(), &body);
    assert!(ok && text.lines().any(|line| line == "done"), "{text}");
}

#[test]
fn the_script_holds_no_command_that_signals_or_looks_up_a_process() {
    let text = std::fs::read_to_string(script()).expect("the script");
    let code: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    for line in code {
        for word in line.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
            assert!(
                !matches!(word, "kill" | "pkill" | "killall" | "ps" | "pgrep"),
                "{line}"
            );
        }
    }
}

/// Writes a program that runs.
fn write_program(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, text).expect("a program");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("the program runs");
}

/// A hosted macOS runner's closing report, with `reader` standing in for `/usr/bin/log` and a
/// program that runs its command in the place of `sudo`, so that no `sudo` runs and none logs the
/// command, which holds the whole predicate: it returns what the report printed and the text of the
/// `disk-faults.txt` it kept.
fn kernel_read_with(reader: &str) -> (String, String) {
    kernel_read_after(reader, "")
}

/// [`kernel_read_with`] after `prepare`, shell text that runs once the evidence directory exists
/// and may use `$evidence`.
fn kernel_read_after(reader: &str, prepare: &str) -> (String, String) {
    kernel_read_run(reader, "#!/bin/sh\nshift\nexec \"$@\"\n", prepare)
}

/// [`kernel_read_after`] with `privilege_program` in the place of the program that runs the read
/// as root.
fn kernel_read_run(reader: &str, privilege_program: &str, prepare: &str) -> (String, String) {
    let state = tempfile::tempdir().expect("a state directory");
    let program = state.path().join("log");
    write_program(&program, reader);
    let privilege = state.path().join("privilege");
    write_program(&privilege, privilege_program);
    let evidence = state.path().join("evidence");
    let body = format!(
        "mkdir -p \"$state\" '{evidence}'\n\
         evidence='{evidence}'\n{prepare}\n\
         echo \"S $(( $(date +%s) - 600 ))\" > \"$samples\"\n\
         export RUNNER_ENVIRONMENT=github-hosted KR_TEST_ARTIFACTS_DIR='{evidence}' \
         KR_DISK_REPORT_LOG='{program}' KR_DISK_REPORT_PRIVILEGE='{privilege}'\n\
         kernel_storage_errors\n\
         echo \"== file\"\ncat '{evidence}/disk-faults.txt' 2>&1\ntrue\n",
        evidence = evidence.display(),
        program = program.display(),
        privilege = privilege.display(),
        prepare = prepare
    );
    let (text, ok) = in_shell(state.path(), &body);
    assert!(ok, "{text}");
    let (printed, kept) = text.split_once("== file\n").expect("the file is shown");
    (printed.to_owned(), kept.to_owned())
}

#[test]
fn a_kernel_log_that_cannot_be_read_is_said_in_the_file_it_leaves_and_never_leaves_it_empty() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, kept) =
        kernel_read_with("#!/bin/sh\necho 'log: cannot open the log store' >&2\nexit 3\n");
    assert!(
        printed.contains("was not read at all (status 3)") && printed.contains("not ruled out"),
        "{printed}"
    );
    assert!(
        kept.contains("was not read at all (status 3)")
            && kept.contains("the reader said: log: cannot open the log store"),
        "{kept}"
    );
}

#[test]
fn a_kernel_log_read_with_no_fault_says_so_in_the_file_and_a_fault_is_counted() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, kept) =
        kernel_read_with("#!/bin/sh\necho 'Timestamp               Ty Process[PID:TID]'\n");
    assert!(
        printed.contains("holds no line about a storage fault"),
        "{printed}"
    );
    assert!(kept.contains("was read: 0 matching lines"), "{kept}");
    let (printed, kept) = kernel_read_with(
        "#!/bin/sh\n\
         echo '2026-11-21 13:01:52.100 Df kernel[0:1a] (apfs) apfs_vnop_pagein: error 5'\n\
         echo '2026-11-21 13:01:53.200 Df ReportCrash[77:2b] cc exited due to SIGBUS'\n",
    );
    assert!(
        printed.contains("holds 2 lines that match a storage fault")
            && printed.contains("from 2026-11-21 13:01:52 to 2026-11-21 13:01:53"),
        "{printed}"
    );
    assert!(kept.contains("was read: 2 matching lines"), "{kept}");
}

#[test]
fn the_kernel_log_is_asked_for_failed_page_ins_and_a_sigbus_as_well_as_failed_writes() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    // The reader keeps the predicate it was given, in the evidence directory's file.
    let (_, kept) = kernel_read_with(
        "#!/bin/sh\nfor word in \"$@\"; do echo \"2026-11-21 13:01:52.100 asked: $word\"; done\n",
    );
    for term in [
        "I/O error",
        "cluster_pageout",
        "cluster_push() failed",
        "trim_list failed",
        "pagein",
        "page-in",
        "SIGBUS",
    ] {
        assert!(
            kept.contains(&format!("CONTAINS \"{term}\"")),
            "{term}: {kept}"
        );
    }
}

/// Whether the system's log would return a line of `process` that says `message`, for `predicate`:
/// macOS evaluates the predicate over the line's process and message as `log show` does.
fn predicate_matches(predicate: &str, process: &str, message: &str) -> bool {
    let directory = tempfile::tempdir().expect("a directory");
    let script = directory.path().join("evaluate.js");
    std::fs::write(
        &script,
        "ObjC.import('Foundation');\n\
         function run(argv) {\n\
         \x20 var p = $.NSPredicate.predicateWithFormat(argv[0]);\n\
         \x20 var line = $({process: argv[1], eventMessage: argv[2]});\n\
         \x20 return p.evaluateWithObject(line) ? 'match' : 'no';\n\
         }\n",
    )
    .expect("a script");
    let out = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript"])
        .arg(&script)
        .args([predicate, process, message])
        .output()
        .expect("osascript runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim() == "match"
}

#[test]
fn the_line_sudo_logs_for_the_read_holds_the_predicate_and_is_not_counted_as_a_fault() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    // The reader keeps the predicate it was given, which is its last word.
    let (_, kept) = kernel_read_with(
        "#!/bin/sh\nfor word in \"$@\"; do last=\"$word\"; done\n\
         echo \"2026-11-21 13:01:52.100 predicate: $last\"\n",
    );
    let predicate = kept
        .lines()
        .find_map(|line| line.split_once(" predicate: "))
        .map(|(_, predicate)| predicate.to_owned())
        .expect("the predicate");
    // What sudo logs about a command it runs: the command, whole.
    let sudo_line = format!(
        "user : TTY=unknown ; PWD=/ ; USER=root ; COMMAND=/usr/bin/log show --last 12m --style compact --predicate {predicate}"
    );
    assert!(
        sudo_line.contains("SIGBUS") && sudo_line.contains("page-in"),
        "the line holds the terms: {sudo_line}"
    );
    assert!(
        !predicate_matches(&predicate, "sudo", &sudo_line),
        "sudo's line of the read counts as a storage fault: {predicate}"
    );
    // The lines that are faults still count.
    for (process, message) in [
        ("kernel", "disk0s2: I/O error"),
        ("kernel", "apfs_vnop_pagein: error 5"),
        ("kernel", "cluster_pageout: failed"),
        ("ReportCrash", "cc exited due to SIGBUS"),
        ("launchd", "a service exited due to SIGBUS"),
    ] {
        assert!(
            predicate_matches(&predicate, process, message),
            "{process}: {message}"
        );
    }
    assert!(!predicate_matches(
        &predicate,
        "kernel",
        "a line about nothing"
    ));
}

#[test]
fn a_read_that_fails_after_it_gave_lines_keeps_them_and_says_how_many() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, kept) = kernel_read_with(
        "#!/bin/sh\n\
         echo '2026-11-21 13:01:52.100 Df kernel[0:1a] (apfs) apfs_vnop_pagein: error 5'\n\
         echo 'log: the store went away' >&2\nexit 3\n",
    );
    assert!(
        printed.contains("was not read at all (status 3)")
            && printed.contains("matching lines read before it ended: 1"),
        "{printed}"
    );
    assert!(
        kept.contains("apfs_vnop_pagein: error 5")
            && kept.contains("was not read at all (status 3)")
            && kept.contains("the reader said: log: the store went away"),
        "{kept}"
    );
}

#[test]
fn a_read_as_root_that_fails_after_it_gave_lines_keeps_them_when_the_read_without_sudo_gives_none()
{
    if cfg!(not(target_os = "macos")) {
        return;
    }
    // The read as root gives one fault and fails; the read without sudo succeeds with no line.
    let (printed, kept) = kernel_read_run(
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\n\
         echo '2026-11-21 13:01:52.100 Df kernel[0:1a] (apfs) apfs_vnop_pagein: error 5'\n\
         exit 1\n",
        "",
    );
    assert!(
        kept.contains("apfs_vnop_pagein: error 5") && kept.contains("was read: 1 matching lines"),
        "{kept}"
    );
    assert!(
        printed.contains("holds 1 lines that match a storage fault"),
        "{printed}"
    );
    // Both reads fail: the lines of the first stay, and the second's words are said too.
    let (printed, kept) = kernel_read_run(
        "#!/bin/sh\necho 'log: the second read failed' >&2\nexit 3\n",
        "#!/bin/sh\n\
         echo '2026-11-21 13:01:52.100 Df kernel[0:1a] (apfs) apfs_vnop_pagein: error 5'\n\
         echo 'sudo: the first read failed' >&2\nexit 1\n",
        "",
    );
    assert!(
        printed.contains("matching lines read before it ended: 1"),
        "{printed}"
    );
    assert!(
        kept.contains("apfs_vnop_pagein: error 5")
            && kept.contains("the reader said: sudo: the first read failed")
            && kept.contains("the reader said: log: the second read failed"),
        "{kept}"
    );
}

#[test]
fn a_file_the_report_cannot_write_is_not_named_as_the_place_of_the_reason() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    // A directory stands where the file belongs, so nothing can be written to it.
    let (printed, _) =
        kernel_read_after("#!/bin/sh\nexit 3\n", "mkdir \"$evidence/disk-faults.txt\"");
    assert!(
        printed.contains("was not read at all") && printed.contains("could not be written"),
        "{printed}"
    );
    assert!(
        !printed.contains("the reason is in disk-faults.txt"),
        "{printed}"
    );
}

/// The disk report's `end` mode, run as the program a job runs, with a hosted macOS runner's
/// environment and nothing of this machine's own: the samples hold one line, so the kernel's log is
/// read; the programs that read it answer at once, and so does `du`. `value` is what the evidence
/// variable holds, or none, and `temporary` is the temporary folder it names in place of the state
/// folder's own `tmp`. Returns what the script printed, both streams together, and the state
/// folder, whose `tmp` is the temporary folder the script works in.
fn end_report(value: Option<&str>, temporary_folder: Option<&str>) -> (String, tempfile::TempDir) {
    let state = tempfile::tempdir().expect("a state directory");
    let bin = state.path().join("bin");
    let temporary = state.path().join("tmp");
    for folder in [
        bin.clone(),
        temporary.clone(),
        state.path().join("home"),
        state.path().join("kr-disk-report"),
    ] {
        std::fs::create_dir_all(folder).expect("a folder");
    }
    write_program(
        &bin.join("du"),
        "#!/bin/sh\nfor last; do :; done\nprintf '0\\t%s\\n' \"$last\"\n",
    );
    let reader = state.path().join("log");
    write_program(&reader, "#!/bin/sh\nexit 0\n");
    let privilege = state.path().join("privilege");
    write_program(&privilege, "#!/bin/sh\nshift\nexec \"$@\"\n");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock")
        .as_secs();
    std::fs::write(
        state.path().join("kr-disk-report/samples"),
        format!("S {} 1000\n", now - 600),
    )
    .expect("the samples");
    let mut command = Command::new("bash");
    command
        .arg(script())
        .args(["end", "the end"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
        )
        .env("HOME", state.path().join("home"))
        .env(
            "TMPDIR",
            temporary_folder.map_or(temporary.clone().into_os_string(), Into::into),
        )
        .env("RUNNER_TEMP", state.path())
        .env("RUNNER_ENVIRONMENT", "github-hosted")
        .env("KR_DISK_REPORT_LOG", &reader)
        .env("KR_DISK_REPORT_PRIVILEGE", &privilege);
    if let Some(value) = value {
        command.env("KR_TEST_ARTIFACTS_DIR", value);
    }
    let output = command.output().expect("bash runs");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (printed, state)
}

/// The `disk-faults.txt` files that stand in a directory of the reader's own under `temporary`.
fn kept_by_the_reader(temporary: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(temporary)
        .expect("lists the temporary folder")
        .filter_map(|entry| {
            let entry = entry.expect("an entry");
            let made = entry
                .file_name()
                .to_string_lossy()
                .starts_with("kr-test-artifacts.");
            let file = entry.path().join("disk-faults.txt");
            (made && file.is_file()).then_some(file)
        })
        .collect()
}

/// Where the run names no evidence directory, the closing report keeps the kernel's log in a
/// directory that the reader makes for the run, and not in a fixed place of `/tmp`.
#[test]
fn an_end_report_with_no_evidence_directory_keeps_the_kernel_log_in_one_the_reader_makes() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, state) = end_report(None, None);
    let kept = kept_by_the_reader(&state.path().join("tmp"));
    assert_eq!(kept.len(), 1, "{printed}");
    let text = std::fs::read_to_string(&kept[0]).expect("the file");
    assert!(
        text.contains("the kernel's log was read: 0 matching lines"),
        "{text}\n{printed}"
    );
}

/// A value the reader refuses is said once by the closing report, which reads the directory once
/// for its two uses of it, and the kernel's log is kept in a directory that the reader makes.
#[test]
fn a_refused_evidence_directory_is_said_once_in_end_mode_and_the_log_is_kept_in_one_the_reader_makes()
 {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, state) = end_report(Some("/usr/kr-evidence-the-reader-refuses"), None);
    assert_eq!(
        printed
            .matches("kr-artifacts: the evidence directory")
            .count(),
        1,
        "{printed}"
    );
    assert!(
        !printed.contains("is not set"),
        "the closing report says that the variable is not set, where the run named it: {printed}"
    );
    assert_eq!(
        kept_by_the_reader(&state.path().join("tmp")).len(),
        1,
        "{printed}"
    );
}

/// Where the reader can make no directory of its own (the temporary folder is one it refuses), the
/// kernel's log stays in the report's own state folder, and the reader says why it made none.
#[test]
fn an_end_report_whose_reader_makes_no_directory_keeps_the_kernel_log_in_its_own_state_folder() {
    if cfg!(not(target_os = "macos")) {
        return;
    }
    let (printed, state) = end_report(None, Some("a-folder-the-reader-refuses"));
    assert!(
        printed.contains("kr-artifacts: no directory of this run's own can be made"),
        "{printed}"
    );
    let text = std::fs::read_to_string(state.path().join("kr-disk-report/disk-faults.txt"))
        .unwrap_or_else(|error| panic!("the file is not in the state folder: {error}\n{printed}"));
    assert!(
        text.contains("the kernel's log was read: 0 matching lines"),
        "{text}"
    );
}

/// The report measures the evidence directory where the run names one and says nothing of one where
/// it names none. Each size line names what it measured, with the measuring itself stood in for.
#[test]
fn the_report_measures_the_evidence_directory_where_the_run_names_one() {
    let state = tempfile::tempdir().expect("a state directory");
    let report = |value: Option<&str>| {
        let setting = match value {
            Some(value) => format!("mkdir -p '{value}'\nexport KR_TEST_ARTIFACTS_DIR='{value}'\n"),
            None => "unset KR_TEST_ARTIFACTS_DIR\n".to_owned(),
        };
        let body = format!(
            "size_of() {{ echo \"  $1 :: ${{2-}}\"; }}\npnpm_store() {{ :; }}\n{setting}report\n"
        );
        let (text, ok) = in_shell(state.path(), &body);
        assert!(ok, "{text}");
        text
    };
    let evidence = state.path().join("evidence");
    let named = report(Some(&evidence.display().to_string()));
    assert!(
        named
            .lines()
            .any(|line| line.starts_with("  the test evidence :: ") && line.ends_with("/evidence")),
        "{named}"
    );
    let unnamed = report(None);
    assert!(!unnamed.contains("the test evidence"), "{unnamed}");
}

/// The report's own directory comes from the reader with the variable not set. Where the run named a
/// value that the reader refused, which its read of that value said, the reader's line that the
/// variable is not set would be false, so it is left out; where the run named none, that line is
/// true and stays, since it says where the log is kept. A directory that the reader cannot make is
/// said in its words, and the function fails.
#[test]
fn the_reports_own_directory_comes_with_no_line_that_says_a_named_variable_is_not_set() {
    let state = tempfile::tempdir().expect("a state directory");
    let temporary = state.path().join("tmp");
    std::fs::create_dir_all(&temporary).expect("a temporary folder");
    let temporary = temporary.display().to_string();
    let own = |value: Option<&str>, folder: &str| {
        let setting = match value {
            Some(value) => format!("export KR_TEST_ARTIFACTS_DIR='{value}'\n"),
            None => "unset KR_TEST_ARTIFACTS_DIR\n".to_owned(),
        };
        let body = format!(
            "{setting}export TMPDIR='{folder}'\nread_evidence 2> /dev/null\n\
             made=\"$(own_directory 2> \"$RUNNER_TEMP/said\")\"\nstatus=$?\n\
             printf 'made=%s\\nstatus=%s\\n' \"$made\" \"$status\"\ncat \"$RUNNER_TEMP/said\"\n"
        );
        let (text, ok) = in_shell(state.path(), &body);
        assert!(ok, "{text}");
        text
    };
    let refused = own(Some("/usr/kr-evidence-the-reader-refuses"), &temporary);
    assert!(refused.contains("status=0"), "{refused}");
    assert!(
        refused
            .lines()
            .any(|line| line.starts_with("made=/") && line.contains("/kr-test-artifacts.")),
        "{refused}"
    );
    assert!(
        !refused.contains("is not set"),
        "the report says that the variable is not set, where the run named it: {refused}"
    );
    let none = own(None, &temporary);
    assert!(none.contains("status=0"), "{none}");
    assert_eq!(
        none.matches("is not set: this run keeps its evidence in ")
            .count(),
        1,
        "{none}"
    );
    let made = own(
        Some("/usr/kr-evidence-the-reader-refuses"),
        "a-folder-the-reader-refuses",
    );
    assert!(made.contains("status=1"), "{made}");
    assert!(
        made.contains("kr-artifacts: no directory of this run's own can be made"),
        "the report does not say why it made no directory: {made}"
    );
}

/// A temporary folder with a line feed in its name makes a directory whose path the reader prints
/// with a line feed in it, and the report cannot take that path from the reader's lines: what follows
/// the last line feed names a folder that the reader did not make. The report keeps no directory of
/// its own and says so in one line of its own that names the temporary folder quoted, so that the line
/// feed shows. None of the reader's lines is printed: the one that says the report keeps its evidence
/// in the directory the reader made would be false, since the report keeps nothing there.
#[test]
fn the_reports_own_directory_is_refused_where_the_temporary_folder_has_a_line_feed_in_its_name() {
    let state = tempfile::tempdir_in("/tmp").expect("a state directory");
    let folder = state.path().join("a\nb");
    std::fs::create_dir_all(&folder).expect("a folder with a line feed in its name");
    let body = format!(
        "unset KR_TEST_ARTIFACTS_DIR\nexport TMPDIR='{}'\nread_evidence 2> /dev/null\n\
         made=\"$(own_directory 2> \"$RUNNER_TEMP/said\")\"\nstatus=$?\n\
         printf 'made=%s\\nstatus=%s\\n' \"$made\" \"$status\"\ncat \"$RUNNER_TEMP/said\"\n",
        folder.display()
    );
    let (text, ok) = in_shell(state.path(), &body);
    assert!(ok, "{text}");
    assert!(
        text.contains("made=\nstatus=1\n"),
        "the report keeps a directory that the reader's lines cannot name: {text}"
    );
    assert!(
        !text.contains("is not set") && !text.contains("keeps its evidence in"),
        "the report prints the reader's line about the evidence directory, which is false here: {text}"
    );
    assert!(
        text.contains("disk-report: the temporary folder $'")
            && text.contains("a\\nb'")
            && text.contains("holds a line feed"),
        "the report does not say why it made no directory: {text}"
    );
}
