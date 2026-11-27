//! The command line stops, before any command runs, when its security library cannot start.
//!
//! The test build of `kr` fails its start when `KR_TEST_CRYPTO_DOWN` names the file it runs from, so
//! a case fails one `kr` and no other. Each case runs the real program, on a host of the test's own
//! with an empty home and on one with a release installed, and compares what it printed with the
//! words themselves.

#![allow(dead_code, unused_imports)]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;
#[cfg(target_os = "linux")]
#[path = "support/user_manager.rs"]
mod user_manager;

include!("support/update_harness.rs");

use std::time::SystemTime;

/// The variable that names the program image whose start fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// What the person is told, as the document's `message` holds it.
const SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can run the command again; if this message comes back, get help at reach.kala.to/support.";

/// The line under it.
const DETAIL: &str = "libsodium could not initialise (sodium_init returned -1)";

/// What the program writes on standard error for a human reader: the sentence, then the detail.
fn two_lines() -> String {
    format!("kr: {SENTENCE}\nkr: detail: {DETAIL}\n")
}

/// The commands a failed start stops, none of which may have run.
const COMMANDS: [&[&str]; 5] = [
    &["host", "update"],
    &["host", "rollback"],
    &["doctor"],
    &["new"],
    &["host", "install"],
];

/// Runs `program` with its start failed: the variable names the file the program runs from.
fn run_down(host: &Host, program: &Path, arguments: &[&str]) -> Output {
    let image = std::fs::canonicalize(program).expect("the program's own file");
    let child = host
        .command(program, arguments)
        .env(DOWN, image)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{} did not start: {error}", program.display()));
    finish_within(child, Duration::from_secs(300))
}

/// A `kr` that no store holds, beside a host with nothing at the store's place.
fn loose_kr() -> PathBuf {
    programs()
        .iter()
        .find(|(name, ..)| *name == "kr")
        .map(|(_, path, ..)| path.clone())
        .expect("a kr is built")
}

/// Runs `case` on each layout a `kr` runs in: from a copy that no store holds, on a host with nothing
/// installed, and as the `kr` of a store whose current release it is.
fn in_each_layout(case: impl Fn(&str, &Host, &Path)) {
    let empty = Host::bare();
    case("an empty home", &empty, &loose_kr());
    drop(empty);

    let installed = Host::bare();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    installed.install(&one);
    case(
        "an installed copy",
        &installed,
        &installed.store.stable(Program::Kr),
    );
}

/// Every path under `root`, with its size and modification time: what a command wrote shows here.
fn listing(root: &Path) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
    fn walk(directory: &Path, found: &mut Vec<(PathBuf, u64, Option<SystemTime>)>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            found.push((path.clone(), metadata.len(), metadata.modified().ok()));
            if metadata.is_dir() {
                walk(&path, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    found.sort();
    found
}

/// A `kr` that cannot start its library says so in two lines and exits 69 for every command that a
/// host or a person reaches for, with the same bytes on an empty home and on an installed copy.
#[test]
fn a_kr_that_cannot_start_its_library_stops_every_command_with_two_lines() {
    in_each_layout(|layout, host, kr| {
        for arguments in COMMANDS {
            let output = run_down(host, kr, arguments);
            let said = String::from_utf8_lossy(&output.stderr).into_owned();
            assert_eq!(
                output.status.code(),
                Some(69),
                "{layout} {arguments:?}: {said}"
            );
            assert!(
                output.stdout.is_empty(),
                "{layout} {arguments:?} wrote on standard output: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert_eq!(said, two_lines(), "{layout} {arguments:?}");
        }
    });
}

/// What asks for no command still answers as it does with a library that starts, and a usage mistake
/// is still a usage mistake: the start check comes after the parse.
#[test]
fn the_version_the_help_and_a_usage_mistake_answer_as_they_do_with_a_library_that_starts() {
    in_each_layout(|layout, host, kr| {
        for arguments in [&["--version"][..], &["--help"], &["frobnicate"]] {
            let started = host.run(kr, arguments);
            let down = run_down(host, kr, arguments);
            assert_eq!(down.status, started.status, "{layout} {arguments:?}");
            assert_eq!(down.stdout, started.stdout, "{layout} {arguments:?}");
            assert_eq!(down.stderr, started.stderr, "{layout} {arguments:?}");
        }
    });
}

/// A `--json` caller gets the one document on standard output, with the new code, and the detail
/// line only on standard error.
#[test]
fn a_json_caller_gets_the_document_alone_and_the_detail_on_standard_error() {
    in_each_layout(|layout, host, kr| {
        let output = run_down(host, kr, &["--json", "host", "rollback"]);
        assert_eq!(output.status.code(), Some(69), "{layout}");
        let said: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{layout}: not one document: {error}"));
        assert_eq!(
            said,
            serde_json::json!({
                "ok": false,
                "code": "LIBRARY_UNAVAILABLE",
                "message": SENTENCE,
                "exit_code": 69,
            }),
            "{layout}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("kr: detail: {DETAIL}\n"),
            "{layout}"
        );
    });
}

/// The bridge of an agent reads frames from standard output, so a failed start writes nothing there.
#[test]
fn the_bridge_writes_no_byte_on_standard_output_when_the_library_cannot_start() {
    in_each_layout(|layout, host, kr| {
        let output = run_down(host, kr, &["bridge", "--stdio"]);
        assert_eq!(output.status.code(), Some(69), "{layout}");
        assert!(
            output.stdout.is_empty(),
            "{layout}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            two_lines(),
            "{layout}"
        );
    });
}

/// A failed start writes nothing: the files of an empty home, and of an installed copy's store, are
/// the same, with the same sizes and times, after every command. A listing shows writes and not
/// reads, and what a start reads is what the program's hold takes.
#[test]
fn a_failed_start_leaves_every_file_of_the_host_as_it_was() {
    in_each_layout(|layout, host, kr| {
        // The harness makes the home and the working folder of its commands at the first command it
        // runs, and the answer to `--version` writes nothing, so they exist before the listing.
        host.run(kr, &["--version"]);
        let before = listing(host.tree.root());
        for arguments in COMMANDS {
            let output = run_down(host, kr, arguments);
            assert_eq!(output.status.code(), Some(69), "{layout} {arguments:?}");
            assert_eq!(
                listing(host.tree.root()),
                before,
                "{layout} {arguments:?} changed a file"
            );
        }
    });
}
