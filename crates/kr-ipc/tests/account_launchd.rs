//! A Mac test run loads nothing into the account's own launchd unless it asks.
//!
//! The decision is a function of the program, its arguments and whether the run asked, so these
//! cases show it without starting a process. A case that needs a run that did not ask puts its
//! assertions in a fixture that a child of the case runs with the variable removed, because a test
//! program cannot change its own environment.

use std::path::Path;
use std::time::Duration;

use kr_ipc::testing::account_launchd::{REFUSAL, VARIABLE, refusal_given};

/// A `launchctl` command that loads, starts, stops or removes a job is refused when the run did
/// not ask, a read is not, and no other program is held. Nothing is refused when the run asked, and
/// only exactly `1` asks.
#[test]
fn a_launchctl_command_that_changes_the_service_manager_is_refused_unless_the_run_asked_exactly_one()
 {
    for program in [
        "/bin/launchctl",
        "launchctl",
        "/some/folder/launchctl",
        "/bin/LaunchCtl",
    ] {
        for arguments in [
            vec!["bootstrap", "gui/501", "/x/y.plist"],
            vec!["kickstart", "-k", "gui/501/job"],
            vec!["bootout", "gui/501/job"],
            vec!["kill", "TERM", "gui/501/job"],
            vec!["load", "/x/y.plist"],
            vec!["submit", "-l", "job", "--", "/bin/sleep"],
            vec!["enable", "gui/501/job"],
            vec!["-x", "print", "gui/501"],
            vec!["--version"],
            vec![],
        ] {
            let refusal = refusal_given(false, Path::new(program), &arguments);
            assert_eq!(
                refusal,
                Some(REFUSAL),
                "{program} {arguments:?} changes the manager and the run did not ask"
            );
            assert!(
                REFUSAL.contains(VARIABLE),
                "the refusal names the variable that asks"
            );
            assert_eq!(
                refusal_given(true, Path::new(program), &arguments),
                None,
                "{program} {arguments:?} is allowed to a run that asked"
            );
        }
        for arguments in [
            vec!["print", "gui/501"],
            vec!["print", "gui/501/com.example.job"],
            vec!["list"],
            vec!["list", "com.example.job"],
        ] {
            assert_eq!(
                refusal_given(false, Path::new(program), &arguments),
                None,
                "{program} {arguments:?} only reads"
            );
        }
    }
    for (program, arguments) in [
        ("/usr/bin/systemctl", vec!["--user", "start", "x.service"]),
        ("systemctl", vec!["daemon-reload"]),
        (
            "/usr/bin/systemd-run",
            vec!["--user", "--scope", "/bin/true"],
        ),
        ("/bin/sleep", vec!["1"]),
        ("/bin/sh", vec!["-c", "launchctl bootstrap"]),
        ("schtasks.exe", vec!["/Create"]),
        ("/bin/launchctl-helper", vec!["bootstrap"]),
    ] {
        assert_eq!(
            refusal_given(false, Path::new(program), &arguments),
            None,
            "{program} is not launchctl, and the rule holds launchd alone"
        );
    }
}

/// Only a run that sets the variable to exactly `1` asks.
#[test]
fn only_a_run_that_sets_the_account_launchd_variable_to_one_asks_for_the_accounts_launchd() {
    use std::ffi::OsStr;

    use kr_ipc::testing::account_launchd::asked_given;

    assert!(asked_given(Some(OsStr::new("1"))));
    for value in ["", "0", "yes", "true", "11", " 1", "1 ", "1\n", "01"] {
        assert!(
            !asked_given(Some(OsStr::new(value))),
            "{value:?} does not ask"
        );
    }
    assert!(!asked_given(None), "no value does not ask");
}

/// What a child of the case checks, with the variable removed: the helper refuses a change and
/// starts nothing, and passes a read to the program.
#[test]
#[ignore = "run by a child of the case with the variable removed"]
#[cfg(unix)]
fn the_helper_fixture_for_a_run_that_did_not_ask() {
    assert!(
        std::env::var_os(VARIABLE).is_none(),
        "the child has the variable removed"
    );
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let (program, ran) = kr_ipc::testing::account_launchd::place_fake_in(folder.path());

    let refused = kr_ipc::testing::account_launchd::launchctl_at(&program, &["bootstrap", "x"])
        .expect_err("a change is refused");
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(refused.to_string(), REFUSAL);
    assert!(!ran.exists(), "a refused change started the program");

    let read = kr_ipc::testing::account_launchd::launchctl_at(&program, &["print", "gui/501"])
        .expect("a read runs the program");
    assert!(read.status.success());
    assert!(ran.exists(), "a read did not reach the program");
}

/// The helper every test source runs `launchctl` through refuses a change of a run that did not
/// ask, without starting the program, and passes a read; and the same decision, for a run that
/// asked, lets the change reach the program.
#[test]
#[cfg(unix)]
fn the_launchctl_helper_refuses_a_change_and_passes_a_read_when_the_run_did_not_ask() {
    use kr_ipc::testing::account_launchd::{launchctl_given, run_fixture};

    let child = run_fixture(
        concat!(
            module_path!(),
            "::the_helper_fixture_for_a_run_that_did_not_ask"
        ),
        None,
    );
    assert!(
        child.passed,
        "the helper of a run that did not ask:\n{}",
        child.log
    );

    let folder = kr_ipc::testing::PrivateTempDir::create();
    let (program, ran) = kr_ipc::testing::account_launchd::place_fake_in(folder.path());
    launchctl_given(true, &program, &["bootstrap", "x"]).expect("a run that asked runs it");
    assert!(
        ran.exists(),
        "a change of a run that asked did not reach the program"
    );
}

/// The bytes of `needle` are in the file at `path`.
fn holds(path: &str, needle: &str) -> bool {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("{path} cannot be read: {error}"));
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The key identifiers that the generated trust file of the tester set holds: the elements of the
/// array of its one constant `TESTER_ROOT_KEYS`, each a literal of exactly 64 lowercase
/// hexadecimal digits between double quotes. Nothing of a comment is read, and nothing outside the
/// array. An element that is not such a literal is an error, and so is an array with none: a
/// search with nothing to look for finds nothing in every program, so a file that names no
/// identifier never passes. No message says an identifier or an element, only where it stands.
fn tester_identifiers(text: &str) -> Result<Vec<String>, String> {
    // The file without its line comments: a `//` that stands outside a literal ends its line.
    let mut code = String::new();
    for line in text.lines() {
        let mut quoted = false;
        let mut previous = ' ';
        for character in line.chars() {
            if character == '"' {
                quoted = !quoted;
            }
            if !quoted && character == '/' && previous == '/' {
                code.pop();
                break;
            }
            code.push(character);
            previous = character;
        }
        code.push('\n');
    }
    if code.matches("TESTER_ROOT_KEYS").count() != 1 {
        return Err("the file does not name TESTER_ROOT_KEYS exactly once".to_owned());
    }
    let declaration = "pub const TESTER_ROOT_KEYS: &[&str] = &[";
    let Some(start) = code.find(declaration) else {
        return Err("TESTER_ROOT_KEYS is not declared as an array of strings".to_owned());
    };
    let rest = &code[start + declaration.len()..];
    let Some(end) = rest.find(']') else {
        return Err("the array of TESTER_ROOT_KEYS does not end".to_owned());
    };
    let mut elements: Vec<&str> = rest[..end].split(',').map(str::trim).collect();
    // A trailing comma leaves one empty piece after the last element.
    if elements.last() == Some(&"") {
        elements.pop();
    }
    let mut identifiers = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let literal = element
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'));
        match literal {
            Some(digits)
                if digits.len() == 64
                    && digits
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                identifiers.push(digits.to_owned());
            }
            _ => {
                return Err(format!(
                    "element {} of TESTER_ROOT_KEYS is not a literal of 64 lowercase hexadecimal digits",
                    index + 1
                ));
            }
        }
    }
    if identifiers.is_empty() {
        return Err("TESTER_ROOT_KEYS holds no identifier".to_owned());
    }
    Ok(identifiers)
}

/// The root of the tester catalogue is in the programs built with the tester set and in no program
/// a release ships: each program of `held_tester` holds every identifier, which is what makes the
/// search a search that can find, and no program of `shipped` holds one. The identifiers and both
/// lists are named, since an empty one searches nothing; no message says an identifier's value.
fn the_tester_root_is_in_the_tester_build_only(
    identifiers: &[String],
    held_tester: &[String],
    shipped: &[String],
) {
    assert!(
        !identifiers.is_empty(),
        "the tester root names the identifiers to look for"
    );
    assert!(
        !held_tester.is_empty() && !shipped.is_empty(),
        "programs of both kinds are named"
    );
    for program in held_tester {
        for identifier in identifiers {
            assert!(
                holds(program, identifier),
                "{program} is built with the tester set and lacks an identifier of the tester root, so the search cannot find one"
            );
        }
    }
    for program in shipped {
        for identifier in identifiers {
            assert!(
                !holds(program, identifier),
                "{program} is a shipped program and holds an identifier of the tester root"
            );
        }
    }
}

/// Writes `bytes` as a file named `name` in `folder` and returns its path.
fn place_program(folder: &Path, name: &str, bytes: &[u8]) -> String {
    let path = folder.join(name);
    std::fs::write(&path, bytes).expect("a program is written");
    path.to_str().expect("a path of text").to_owned()
}

/// What the check of the tester root says where it fails, or nothing where it passes. A case
/// compares that message: a panic of another kind, such as a program that cannot be read, is no
/// failure of the check, and the assertion that a case makes stands in the case's own body.
fn failure_of(identifiers: &[String], held: &[String], shipped: &[String]) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        the_tester_root_is_in_the_tester_build_only(identifiers, held, shipped);
    }))
    .err()
    .map(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
            })
            .unwrap_or_default()
    })
}

/// The reader of the generated trust file takes the elements of the array of the one constant, and
/// nothing outside it: not a literal of another constant, whatever its digits; a file with no
/// element, no such constant or the constant twice fails.
#[test]
fn the_tester_identifiers_are_the_64_digit_literals_of_the_generated_file() {
    let first = "ab".repeat(32);
    let second = "01".repeat(32);
    let text = format!(
        "pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{first}\",\n    \"{second}\",\n];\n\
         // {first}\n\
         const SHORT: &str = \"{}\";\n\
         const LONG: &str = \"{}\";\n\
         const CAPITAL: &str = \"{}\";\n\
         const OTHER: &str = \"{}\";\n",
        "a".repeat(63),
        "a".repeat(65),
        "AB".repeat(32),
        "xy".repeat(32),
    );
    assert_eq!(tester_identifiers(&text), Ok(vec![first, second]));
    assert!(tester_identifiers("pub const TESTER_ROOT_KEYS: &[&str] = &[];\n").is_err());
    assert!(tester_identifiers("").is_err());
    let twice =
        "pub const TESTER_ROOT_KEYS: &[&str] = &[];\npub const TESTER_ROOT_KEYS: &[&str] = &[];\n";
    assert!(tester_identifiers(twice).is_err());
    let unended = format!(
        "pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{}\",\n",
        "ab".repeat(32)
    );
    assert!(tester_identifiers(&unended).is_err());
}

/// The reader takes nothing from a comment: an identifier in a comment above the constant, beside
/// an element or between two is not read, and a file whose only identifier stands in a comment
/// names none and fails.
#[test]
fn the_tester_identifiers_take_nothing_from_a_comment() {
    let (good, commented) = ("ab".repeat(32), "01".repeat(32));
    let text = [
        format!("/// \"{commented}\""),
        "pub const TESTER_ROOT_KEYS: &[&str] = &[".to_owned(),
        format!("    // \"{commented}\","),
        format!("    \"{good}\", // \"{commented}\""),
        "];".to_owned(),
    ]
    .join("\n");
    assert_eq!(tester_identifiers(&text), Ok(vec![good]));

    let only_in_a_comment =
        format!("pub const TESTER_ROOT_KEYS: &[&str] = &[\n    // \"{commented}\",\n];\n");
    assert!(tester_identifiers(&only_in_a_comment).is_err());
}

/// An element of the array that is not an identifier is an error, wherever it stands: a bad one
/// beside a good one fails the file and does not drop out of it. Each message says which element
/// and never says what it holds.
#[test]
fn an_element_that_is_not_an_identifier_is_an_error() {
    let good = "ab".repeat(32);
    let array = |elements: &[String]| {
        let body: String = elements
            .iter()
            .map(|element| format!("    {element},\n"))
            .collect();
        format!("pub const TESTER_ROOT_KEYS: &[&str] = &[\n{body}];\n")
    };
    let literal = |digits: &str| format!("\"{digits}\"");
    assert_eq!(
        tester_identifiers(&array(&[literal(&good)])),
        Ok(vec![good.clone()]),
        "the control: one good element"
    );
    let bad = [
        literal(&"AB".repeat(32)),
        literal(&"a".repeat(63)),
        literal(&"a".repeat(65)),
        literal(&"xy".repeat(32)),
        "OTHER".to_owned(),
        String::new(),
    ];
    for element in &bad {
        let after = tester_identifiers(&array(&[literal(&good), element.clone()]));
        assert_eq!(
            after,
            Err(
                "element 2 of TESTER_ROOT_KEYS is not a literal of 64 lowercase hexadecimal digits"
                    .to_owned()
            ),
            "a bad element after a good one is an error"
        );
        let before = tester_identifiers(&array(&[element.clone(), literal(&good)]));
        assert_eq!(
            before,
            Err(
                "element 1 of TESTER_ROOT_KEYS is not a literal of 64 lowercase hexadecimal digits"
                    .to_owned()
            ),
            "a bad element before a good one is an error"
        );
    }
}

/// The check passes where the program built with the tester set holds each identifier and the
/// shipped program holds none.
#[test]
fn the_tester_root_check_passes_where_the_tester_build_alone_holds_it() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = vec!["ab".repeat(32), "01".repeat(32)];
    let tester = place_program(
        folder.path(),
        "tester",
        format!("code {} between {} code", identifiers[0], identifiers[1]).as_bytes(),
    );
    let shipped = place_program(folder.path(), "shipped", b"code that names no identifier");
    assert_eq!(
        failure_of(&identifiers, &[tester], &[shipped]),
        None,
        "the tester build holds both identifiers and the shipped program none"
    );
}

/// The check fails where it cannot find what it looks for or where it finds it in the wrong
/// place: a program built with the tester set that lacks one identifier, a shipped program that
/// holds one, no identifier to look for, and no program of one kind.
#[test]
fn the_tester_root_check_fails_where_the_search_cannot_find_it_or_finds_it_in_a_shipped_program() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = vec!["ab".repeat(32), "01".repeat(32)];
    let both = format!("code {} between {} code", identifiers[0], identifiers[1]);
    let holds_both = [place_program(folder.path(), "holds-both", both.as_bytes())];
    let holds_one = [place_program(
        folder.path(),
        "holds-one",
        identifiers[0].as_bytes(),
    )];
    let holds_none = [place_program(
        folder.path(),
        "holds-none",
        b"code that names none",
    )];
    let said = failure_of;

    assert_eq!(
        said(&identifiers, &holds_both, &holds_none),
        None,
        "the control: the tester build holds both and the shipped program none"
    );
    assert_eq!(
        said(&identifiers, &holds_one, &holds_none),
        Some(format!(
            "{} is built with the tester set and lacks an identifier of the tester root, so the search cannot find one",
            holds_one[0]
        )),
        "a tester build that lacks one identifier fails the search"
    );
    assert_eq!(
        said(&identifiers, &holds_both, &holds_one),
        Some(format!(
            "{} is a shipped program and holds an identifier of the tester root",
            holds_one[0]
        )),
        "a shipped program that holds one identifier fails the check"
    );
    assert_eq!(
        said(&[], &holds_both, &holds_none).as_deref(),
        Some("the tester root names the identifiers to look for"),
        "no identifier to look for fails the check"
    );
    assert_eq!(
        said(&identifiers, &[], &holds_none).as_deref(),
        Some("programs of both kinds are named"),
        "no program built with the tester set fails the check"
    );
    assert_eq!(
        said(&identifiers, &holds_both, &[]).as_deref(),
        Some("programs of both kinds are named"),
        "no shipped program fails the check"
    );
}

/// KR-REQ-03.02: a program a release ships holds neither the sentence of the refusal nor the name of
/// the variable that asks, and the programs built for the suites hold both. A shipped program that
/// held the test-only launchd refusal would refuse the person's own per-user service.
///
/// The second half is what makes the first one a search that can find: a program with the
/// `testing` features carries the bytes, so a shipped program that does not is not one that was
/// searched for the wrong thing. `scripts/shipped-hold-gate.sh` builds the programs in the release
/// profile, each alone as a release tree builds it and in the build of the whole workspace, and the
/// suites' own with the feature, and names them in `KR_SHIPPED_HELD` and `KR_SHIPPED_PROGRAMS`, one
/// path to a line.
///
/// The control daemon built with the tester set holds the tester root's key identifier, which the
/// generated trust file names; no shipped program holds it. The gate names the daemon in
/// `KR_SHIPPED_TESTER_HELD`.
#[test]
#[ignore = "reads the programs that KR_SHIPPED_HELD, KR_SHIPPED_TESTER_HELD and KR_SHIPPED_PROGRAMS name; scripts/shipped-hold-gate.sh builds them and runs this"]
fn a_shipped_program_holds_none_of_the_launchd_refusal() {
    let paths = |variable: &str| -> Vec<String> {
        std::env::var(variable)
            .unwrap_or_else(|_| panic!("{variable} names the programs to read"))
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let held = paths("KR_SHIPPED_HELD");
    let tester_held = paths("KR_SHIPPED_TESTER_HELD");
    let shipped = paths("KR_SHIPPED_PROGRAMS");
    assert!(
        !held.is_empty() && !shipped.is_empty(),
        "programs of both kinds are named"
    );
    assert!(
        held.iter().any(|program| is_named_kr(program)),
        "a held program is named kr, so the search for the start seam has a program to read"
    );
    for program in &held {
        assert!(
            holds(program, REFUSAL),
            "{program} is built with the feature and holds no refusal, so the search cannot find one"
        );
        assert!(
            holds(program, VARIABLE),
            "{program} is built with the feature and does not hold the variable's name"
        );
    }
    for program in &shipped {
        assert!(
            !holds(program, REFUSAL),
            "{program} is a shipped program and holds the launchd refusal"
        );
        assert!(
            !holds(program, VARIABLE),
            "{program} is a shipped program and holds the name of the variable that asks"
        );
    }
    the_stand_in_seams_bytes_are_in_the_suites_programs_only(&held, &shipped);
    the_start_seam_is_in_the_suites_kr_only(&held, &shipped);
    the_login_start_seams_are_in_the_suites_kr_only(&held, &shipped);
    the_agent_hook_seams_are_in_the_suites_kr_only(&held, &shipped);

    let generated = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../kr-plugin-catalogue/src/seed_trust_tester.rs");
    let text = std::fs::read_to_string(&generated).unwrap_or_else(|error| {
        panic!("the generated trust file of the tester set cannot be read: {error}")
    });
    let identifiers = tester_identifiers(&text).unwrap_or_else(|error| panic!("{error}"));
    the_tester_root_is_in_the_tester_build_only(&identifiers, &tester_held, &shipped);
}

/// The system a program is built for, read from the first bytes of the file, which no list of the
/// system that runs the test can replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    Linux,
    Mac,
}

/// The system of the program at `path`: an ELF file is Linux's, a Mach-O file (thin or universal)
/// is macOS's. Any other format fails the test, since a search that cannot tell where a program's
/// code is compiled cannot say what it should find.
fn system_of(path: &str) -> System {
    use std::io::Read as _;

    let mut magic = [0_u8; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .unwrap_or_else(|error| panic!("{path} cannot be read: {error}"));
    match magic {
        [0x7f, b'E', b'L', b'F'] => System::Linux,
        [0xcf | 0xce, 0xfa, 0xed, 0xfe]
        | [0xfe, 0xed, 0xfa, 0xce | 0xcf]
        | [0xca, 0xfe, 0xba, 0xbe] => System::Mac,
        other => panic!("{path} is a program of a format this test does not know: {other:02x?}"),
    }
}

/// The three inputs that a test build of `kr` takes from its environment for the start at login and
/// at boot: the folder at which the check of who can write a unit's program stops, the login
/// manager's folder, and the number of the account that the root refusal reads. Each would be a way
/// around a safety check in a program a person runs. The test build of `kr` holds each name where
/// the code that reads it is compiled for the program's system, so that a search which finds
/// nothing is not one that cannot find; no shipped program of any system holds one.
///
/// The check of who can write a program's folders is called for a unit on Linux and for the login
/// item on both systems, and its stopping folder is read wherever the check is compiled: a program
/// of either system holds that name. The login manager's folder is read by the lingering command,
/// which only Linux runs: a macOS program drops it. The account's number is read on both systems.
fn the_login_start_seams_are_in_the_suites_kr_only(held: &[String], shipped: &[String]) {
    let needles = [
        (
            "the variable that stops the writers' check",
            "KR_TESTING_WRITERS_TOP",
            &[System::Linux, System::Mac][..],
        ),
        (
            "the variable that names the login manager's folder",
            "KR_TESTING_LOGIN_FOLDER",
            &[System::Linux][..],
        ),
        (
            "the variable that sets the account's number",
            "KR_TESTING_ACCOUNT_NUMBER",
            &[System::Linux, System::Mac][..],
        ),
    ];
    for program in held {
        if is_named_kr(program) {
            let system = system_of(program);
            for (what, needle, compiled_for) in needles {
                if compiled_for.contains(&system) {
                    assert!(
                        holds(program, needle),
                        "{program} is built with the feature for {system:?} and does not hold {what}"
                    );
                }
            }
        }
    }
    for program in shipped {
        for (what, needle, _) in needles {
            assert!(
                !holds(program, needle),
                "{program} is a shipped program and holds {what}"
            );
        }
    }
}

/// The seams of `kr agent hook`: the names of the variables that make its test build fail the start
/// of the thread of its deadline, panic in its work, hold the thread that writes its answer, hold a
/// thread after it took the answer and fail the start of the thread that writes. The test build of
/// `kr` holds them, so that a search which finds nothing is not one that cannot find; no shipped
/// program holds any of them.
fn the_agent_hook_seams_are_in_the_suites_kr_only(held: &[String], shipped: &[String]) {
    let needles = [
        (
            "the variable that fails the start of the thread of the deadline",
            "KR_TEST_HOOK_NO_WATCHDOG",
        ),
        (
            "the variable that makes the work panic",
            "KR_TEST_HOOK_PANIC",
        ),
        (
            "the variable that holds the thread that writes the answer",
            "KR_TEST_HOOK_HOLD_WRITER",
        ),
        (
            "the variable that holds a thread after it took the answer",
            "KR_TEST_HOOK_HOLD_AFTER_TAKE",
        ),
        (
            "the variable that fails the start of the thread that writes the answer",
            "KR_TEST_HOOK_NO_WRITER",
        ),
    ];
    for program in held {
        if is_named_kr(program) {
            for (what, needle) in needles {
                assert!(
                    holds(program, needle),
                    "{program} is built with the feature and does not hold {what}"
                );
            }
        }
    }
    for program in shipped {
        for (what, needle) in needles {
            assert!(
                !holds(program, needle),
                "{program} is a shipped program and holds {what}"
            );
        }
    }
}

/// Whether the file at `path` is the command line's program, whose file stem is `kr`.
fn is_named_kr(path: &str) -> bool {
    std::path::Path::new(path)
        .file_stem()
        .is_some_and(|name| name == "kr")
}

/// The seam of the security library's start: the name of the variable that fails one program's start
/// and the sentence of a program that called the library before its start check. The test build of
/// `kr` holds both, so that a search which finds nothing is not one that cannot find; no shipped
/// program holds either. The held build of the control daemon is not asked for them: the daemon
/// makes no start check, and its held build has no seam for one. The worker, the plugin host and
/// the description process take the seam from a dev-dependency of their own tests, so no build of
/// them with it is made here.
fn the_start_seam_is_in_the_suites_kr_only(held: &[String], shipped: &[String]) {
    const DOWN_VARIABLE: &str = "KR_TEST_CRYPTO_DOWN";
    const ORDER_SENTENCE: &str = "kr-crypto: a library call came before the start check";
    let needles = [
        ("the variable that fails a start", DOWN_VARIABLE),
        (
            "the sentence of a call before the start check",
            ORDER_SENTENCE,
        ),
    ];
    for program in held {
        if is_named_kr(program) {
            for (what, needle) in needles {
                assert!(
                    holds(program, needle),
                    "{program} is built with the feature and does not hold {what}"
                );
            }
        }
    }
    for program in shipped {
        for (what, needle) in needles {
            assert!(
                !holds(program, needle),
                "{program} is a shipped program and holds {what}"
            );
        }
    }
}

/// The seam of a test run's stand-in service manager: the name of its variable, the sentence of its
/// refusal and the file name of its marker. The programs built with the `testing` features hold all
/// three on macOS, which is where the seam is exercised, so that a search that finds nothing is not
/// one that cannot find; no shipped program of a platform that compiles the seam holds any.
#[cfg(unix)]
fn the_stand_in_seams_bytes_are_in_the_suites_programs_only(held: &[String], shipped: &[String]) {
    use kr_ipc::testing::manager_stand_in::{MARKER_NAME, STAND_IN_REFUSAL, VARIABLE};

    let needles = [
        ("the name of the variable that names a stand-in", VARIABLE),
        ("the stand-in refusal", STAND_IN_REFUSAL),
        ("the marker's file name", MARKER_NAME),
    ];
    if cfg!(target_os = "macos") {
        for program in held {
            for (what, needle) in needles {
                assert!(
                    holds(program, needle),
                    "{program} is built with the feature and does not hold {what}"
                );
            }
        }
    }
    for program in shipped {
        for (what, needle) in needles {
            assert!(
                !holds(program, needle),
                "{program} is a shipped program and holds {what}"
            );
        }
    }
}

/// Nothing: a platform with no stand-in seam compiles none of its bytes.
#[cfg(not(unix))]
fn the_stand_in_seams_bytes_are_in_the_suites_programs_only(_held: &[String], _shipped: &[String]) {
}

/// What a child of the case checks, with the variable removed: a command that changes the manager
/// is not `/bin/launchctl`, and a read is.
#[test]
#[ignore = "run by a child of the case with the variable removed"]
#[cfg(unix)]
fn the_command_fixture_for_a_run_that_did_not_ask() {
    use kr_ipc::testing::account_launchd::{LAUNCHCTL, command};

    assert!(
        std::env::var_os(VARIABLE).is_none(),
        "the child has the variable removed"
    );
    let change = command(&["bootstrap", "gui/501", "/x/y.plist"]);
    assert_ne!(change.get_program(), LAUNCHCTL, "a change is refused");
    let output = command(&["bootout", "gui/501/job"])
        .output()
        .expect("the refusal runs");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim_end(),
        REFUSAL,
        "the refusal says why"
    );
    assert_eq!(
        command(&["print", "gui/501"]).get_program(),
        LAUNCHCTL,
        "a read is run"
    );
}

/// What a child of the case checks, with the variable set to `1`: a command that changes the
/// manager is `/bin/launchctl`.
#[test]
#[ignore = "run by a child of the case with the variable set"]
#[cfg(unix)]
fn the_command_fixture_for_a_run_that_asked() {
    use kr_ipc::testing::account_launchd::{LAUNCHCTL, command};

    let change = command(&["bootstrap", "gui/501", "/x/y.plist"]);
    assert_eq!(change.get_program(), LAUNCHCTL, "a run that asked runs it");
    assert_eq!(
        change.get_args().collect::<Vec<_>>(),
        ["bootstrap", "gui/501", "/x/y.plist"]
    );
}

/// The command a test source builds for `launchctl` is the program only where the run may run it:
/// a change of a run that did not ask is a shell that says why and ends with status 1.
#[test]
#[cfg(unix)]
fn the_launchctl_command_of_a_run_that_did_not_ask_is_a_refusal_and_a_read_is_launchctl() {
    use kr_ipc::testing::account_launchd::run_fixture;

    let without = run_fixture(
        concat!(
            module_path!(),
            "::the_command_fixture_for_a_run_that_did_not_ask"
        ),
        None,
    );
    assert!(without.passed, "a run that did not ask:\n{}", without.log);
    let with = run_fixture(
        concat!(module_path!(), "::the_command_fixture_for_a_run_that_asked"),
        Some("1"),
    );
    assert!(with.passed, "a run that asked:\n{}", with.log);
}

/// What `/usr/bin/env` prints of a program started with a cleared environment that was given the
/// run's asking as `value`.
#[cfg(unix)]
fn environment_given(value: Option<&str>) -> String {
    let mut command = std::process::Command::new("/usr/bin/env");
    command.env_clear();
    kr_ipc::testing::account_launchd::pass_the_ask_from(
        &mut command,
        value.map(std::ffi::OsStr::new),
    );
    String::from_utf8_lossy(&command.output().expect("env runs").stdout).into_owned()
}

/// A program started with a cleared environment holds the run's asking exactly as the run has it,
/// and holds none when the run has none: the value is not normalised to `1`.
#[test]
#[cfg(unix)]
fn the_ask_a_run_holds_reaches_a_program_started_with_a_cleared_environment() {
    assert_eq!(
        environment_given(Some("1")).trim_end(),
        format!("{VARIABLE}=1")
    );
    assert_eq!(
        environment_given(Some("yes")).trim_end(),
        format!("{VARIABLE}=yes"),
        "the value is the run's own"
    );
    assert_eq!(
        environment_given(None),
        "",
        "a run that holds none gives none"
    );
}

/// What a child of the case checks, with the variable set to `1`: a program the started
/// environment gives starts holds it.
#[test]
#[ignore = "run by a child of the case with the variable set"]
#[cfg(unix)]
fn the_started_environment_fixture_for_a_run_that_asked() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let environment =
        kr_ipc::testing::started_environment::StartedEnvironment::within(folder.path());
    let mut command = std::process::Command::new("/usr/bin/env");
    environment.apply(&mut command);
    let printed = String::from_utf8_lossy(&command.output().expect("env runs").stdout).into_owned();
    assert!(
        printed.lines().any(|line| line == format!("{VARIABLE}=1")),
        "the started program does not hold the run's asking: {printed}"
    );
}

/// The environment a test gives the program it starts carries the run's asking on to it, the
/// service definition's daemon among what it starts.
#[test]
#[cfg(unix)]
fn a_program_the_started_environment_gives_a_cleared_environment_still_holds_the_run_ask() {
    let child = kr_ipc::testing::account_launchd::run_fixture(
        concat!(
            module_path!(),
            "::the_started_environment_fixture_for_a_run_that_asked"
        ),
        Some("1"),
    );
    assert!(child.passed, "a run that asked:\n{}", child.log);
}

/// A case stands down exactly where the platform is a Mac and the run did not ask with exactly `1`.
#[test]
fn a_run_stands_down_where_the_platform_is_a_mac_and_the_run_did_not_ask() {
    use std::ffi::OsStr;

    use kr_ipc::testing::account_launchd::stands_down_given;

    assert!(stands_down_given(None, true));
    for value in ["", "0", "yes", "11", " 1"] {
        assert!(
            stands_down_given(Some(OsStr::new(value)), true),
            "{value:?} does not ask, so a Mac stands down"
        );
    }
    assert!(!stands_down_given(Some(OsStr::new("1")), true));
    for value in [None, Some(OsStr::new("1")), Some(OsStr::new("yes"))] {
        assert!(
            !stands_down_given(value, false),
            "no other platform stands down, whatever the value ({value:?})"
        );
    }
}

/// A launch of a run that did not ask is refused on a Mac, naming the variable and the head a case
/// begins with, and is refused nowhere else.
#[test]
fn a_launch_where_the_run_did_not_ask_is_refused_on_a_mac_and_nowhere_else() {
    use std::ffi::OsStr;

    use kr_ipc::testing::account_launchd::require_given;

    let refusal =
        require_given(None, true, "a session create").expect_err("a Mac that did not ask");
    assert!(
        refusal.starts_with("a session create would load a job"),
        "{refusal}"
    );
    assert!(refusal.contains(VARIABLE), "{refusal}");
    assert!(
        refusal.contains("account_launchd::stands_down"),
        "{refusal}"
    );
    assert!(require_given(Some(OsStr::new("yes")), true, "x").is_err());
    assert!(require_given(Some(OsStr::new("1")), true, "x").is_ok());
    assert!(require_given(None, false, "x").is_ok());
}

/// The notice is one line that begins with the case's whole name and says what would have loaded a
/// job and what asks for it.
#[test]
fn the_notice_of_a_stand_down_names_the_case_and_what_would_load_and_is_one_line() {
    use kr_ipc::testing::account_launchd::notice;

    let line = notice("tests::a_case", "the service start");
    assert!(
        line.starts_with("stood down tests::a_case: the service start needs "),
        "{line}"
    );
    assert!(line.contains(VARIABLE), "{line}");
    assert!(line.ends_with('\n'), "{line:?}");
    assert_eq!(line.matches('\n').count(), 1, "{line:?}");
}

/// What a child of the case runs: a case that stands down, which only reports its own passing.
#[test]
#[ignore = "run by a child of the case"]
#[cfg(target_os = "macos")]
fn the_stood_down_fixture() {
    let _ = kr_ipc::testing::account_launchd::stands_down("a probe");
}

/// A case that stands down shows its notice, with its whole name, in a default run and in a run that
/// shows the output of passing cases, and a run that asked shows none.
#[test]
#[cfg(target_os = "macos")]
fn a_stood_down_case_shows_its_notice_in_a_default_run_and_in_one_that_shows_output() {
    use kr_ipc::testing::account_launchd::run_fixture_with;

    let fixture = concat!(module_path!(), "::the_stood_down_fixture");
    for options in [&[][..], &["--show-output"][..]] {
        let run = run_fixture_with(fixture, None, options);
        assert!(run.passed, "{options:?}: {}", run.log);
        assert!(
            run.log.contains(
                "stood down the_stood_down_fixture: a probe needs the account's own launchd"
            ),
            "{options:?}: {}",
            run.log
        );
        assert_eq!(
            run.log.matches("stood down ").count(),
            1,
            "{options:?}: {}",
            run.log
        );
    }
    let asked = run_fixture_with(fixture, Some("1"), &["--show-output"]);
    assert!(asked.passed, "{}", asked.log);
    assert!(!asked.log.contains("stood down"), "{}", asked.log);
}

/// What a child of the case runs: a launch function's guard.
#[test]
#[ignore = "run by a child of the case"]
#[cfg(target_os = "macos")]
fn the_launch_guard_fixture() {
    kr_ipc::testing::account_launchd::require("a probe");
}

/// The guard of a launch function panics, naming the variable, in a run that did not ask on a Mac,
/// and passes in one that asked.
#[test]
#[cfg(target_os = "macos")]
fn a_launch_function_of_a_run_that_did_not_ask_panics_naming_the_variable_and_passes_where_it_asked()
 {
    use kr_ipc::testing::account_launchd::run_fixture;

    let fixture = concat!(module_path!(), "::the_launch_guard_fixture");
    let refused = run_fixture(fixture, None);
    assert!(!refused.passed, "{}", refused.log);
    assert!(
        refused.log.contains("a probe would load a job"),
        "{}",
        refused.log
    );
    assert!(refused.log.contains(VARIABLE), "{}", refused.log);
    let asked = run_fixture(fixture, Some("1"));
    assert!(asked.passed, "{}", asked.log);
}

/// A program makes a session when it is `kr` and its first argument that is no option is `new`, its
/// alias `n`, or `workflow`.
#[test]
fn a_create_is_the_first_word_that_is_no_option_and_is_new_or_its_alias_or_workflow() {
    use kr_ipc::testing::account_launchd::creates_a_session;

    let kr = Path::new("/usr/local/bin/kr");
    for arguments in [
        &["new"][..],
        &["n"],
        &["workflow"],
        &["--json", "new"],
        &["--json", "n", "--headless"],
    ] {
        assert!(
            creates_a_session(kr, arguments),
            "kr {arguments:?} makes a session"
        );
    }
    for arguments in [
        &["ls"][..],
        &["close", "x"],
        &["attach", "new"],
        &[],
        &["--json"],
    ] {
        assert!(
            !creates_a_session(kr, arguments),
            "kr {arguments:?} makes none"
        );
    }
    assert!(creates_a_session(Path::new("kr.exe"), &["new"]));
    for program in ["kr-controller", "sh", "krypton"] {
        assert!(
            !creates_a_session(Path::new(program), &["new"]),
            "{program} new is not kr"
        );
    }
}

/// Shell text makes a session when it runs `kr` with that command word, and not when it only names
/// the words.
#[test]
fn a_shell_text_that_runs_kr_new_is_a_create_and_one_that_only_names_it_is_not() {
    use kr_ipc::testing::account_launchd::creates_in_text;

    for text in [
        "kr new --shell x",
        "cd /x && kr n",
        "/usr/local/bin/kr --json new",
        "kr workflow run",
    ] {
        assert!(creates_in_text(text), "{text:?} makes a session");
    }
    for text in ["echo new", "kr ls new", "krypton new", "", "kr"] {
        assert!(!creates_in_text(text), "{text:?} makes none");
    }
}

/// What a child of the case runs: each wrapper refuses a command that makes a session exactly when
/// the run did not ask, and none refuses another command.
#[test]
#[ignore = "run by a child of the case"]
#[cfg(target_os = "macos")]
fn the_wrapper_fixture_for_commands_that_make_a_session_and_commands_that_do_not() {
    use std::panic::catch_unwind;

    use kr_ipc::testing::account_launchd::{
        asked, require_for_arguments, require_for_command, require_for_text,
    };

    let kr = Path::new("kr");
    require_for_command("a probe", kr, &["ls"]);
    require_for_command("a probe", Path::new("sh"), &["new"]);
    require_for_arguments("a probe", &["--json", "close", "x"]);
    require_for_text("a probe", "echo new");
    let refused = [
        catch_unwind(|| require_for_command("a probe", Path::new("kr"), &["new"])),
        catch_unwind(|| require_for_arguments("a probe", &["--json", "n"])),
        catch_unwind(|| require_for_text("a probe", "cd /x && kr workflow run")),
    ];
    for result in refused {
        assert_eq!(
            result.is_err(),
            !asked(),
            "a wrapper refuses exactly where the run did not ask"
        );
    }
}

/// The wrappers refuse only a command that makes a session, and only where the run did not ask.
#[test]
#[cfg(target_os = "macos")]
fn the_wrappers_refuse_a_command_that_makes_a_session_and_pass_every_other() {
    use kr_ipc::testing::account_launchd::run_fixture;

    let fixture = concat!(
        module_path!(),
        "::the_wrapper_fixture_for_commands_that_make_a_session_and_commands_that_do_not"
    );
    for asked in [None, Some("1")] {
        let run = run_fixture(fixture, asked);
        assert!(run.passed, "{asked:?}: {}", run.log);
    }
}

/// A fixture's program that did not end with success is told as one: the record keeps how it ended,
/// and the last line of the log names it, so that a program the system killed before it printed
/// anything is not read as one that printed nothing.
#[test]
#[cfg(unix)]
fn a_fixture_program_that_did_not_end_with_success_says_how_it_ended() {
    use std::os::unix::process::ExitStatusExt as _;

    use kr_ipc::testing::account_launchd::run_fixture_as;

    let folder = kr_ipc::testing::PrivateTempDir::create();
    let place = |name: &str, text: &str| {
        let program = folder.path().join(name);
        kr_ipc::testing::place_script(&program, text);
        program
    };

    let killed = run_fixture_as(
        &place("killed", "#!/bin/sh\nkill -9 $$\n"),
        "the_fixture",
        &[],
    );
    assert!(!killed.passed);
    assert_eq!(killed.status.and_then(|status| status.signal()), Some(9));
    assert_eq!(
        killed.log,
        "the program of fixture the_fixture did not end with success: signal: 9 (SIGKILL)\n"
    );

    let failed = run_fixture_as(
        &place("failed", "#!/bin/sh\nprintf said\nexit 3\n"),
        "a::b",
        &[],
    );
    assert!(!failed.passed);
    assert_eq!(failed.status.and_then(|status| status.code()), Some(3));
    assert_eq!(
        failed.log,
        "said\nthe program of fixture b did not end with success: exit status: 3\n"
    );

    let passed = run_fixture_as(
        &place("passed", "#!/bin/sh\necho 'test result: ok. 1 passed;'\n"),
        "the_fixture",
        &[],
    );
    assert!(passed.passed && passed.status.is_some_and(|status| status.success()));
    assert_eq!(passed.log, "test result: ok. 1 passed;\n");
}

/// A fixture that has not ended within its bound is ended by the helper: the run did not pass, the
/// last line of its log names the bound, and the program's status is the kill that ended it.
#[test]
fn a_fixture_that_outlives_its_bound_is_ended_and_does_not_pass() {
    use kr_ipc::testing::account_launchd::run_fixture_within;

    let bound = Duration::from_secs(2);
    let run = run_fixture_within(
        concat!(module_path!(), "::the_fixture_that_sleeps_past_its_bound"),
        bound,
    );
    assert!(!run.passed, "{}", run.log);
    let last = run.log.lines().last().unwrap_or_default();
    assert!(
        last.contains(&format!("did not end within {bound:?}")),
        "{}",
        run.log
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;

        assert_eq!(
            run.status.and_then(|status| status.signal()),
            Some(9),
            "{}",
            run.log
        );
    }
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_sleeps_past_its_bound() {
    std::thread::sleep(Duration::from_secs(20));
}

/// How many bytes the fixture below writes to each stream: far more than a pipe holds.
const GREAT: usize = 4 * 1024 * 1024;

/// A fixture that writes far more than a pipe holds to each stream and ends in time passes, and its
/// log holds every byte: the helper reads both streams while the program runs, so that neither
/// holds the program.
#[test]
fn a_fixture_that_writes_more_than_a_pipe_holds_on_each_stream_is_read_whole() {
    use kr_ipc::testing::account_launchd::run_fixture_within;

    let run = run_fixture_within(
        concat!(module_path!(), "::the_fixture_that_writes_a_great_deal"),
        Duration::from_secs(120),
    );
    let last = run.log.lines().last().unwrap_or_default();
    assert!(run.passed, "{last}");
    assert_eq!(run.log.matches('#').count(), GREAT, "{last}");
    assert_eq!(run.log.matches('%').count(), GREAT, "{last}");
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_writes_a_great_deal() {
    use std::io::Write as _;

    // The error stream first: a helper that read the output stream to its end before it looked at
    // this one would hold the program here for good.
    let mut error = std::io::stderr().lock();
    error
        .write_all(&vec![b'%'; GREAT])
        .expect("writes the error stream");
    error.flush().expect("flushes the error stream");
    let mut output = std::io::stdout().lock();
    output
        .write_all(&vec![b'#'; GREAT])
        .expect("writes the output stream");
    output.flush().expect("flushes the output stream");
}

/// A process that a fixture started and left running holds the fixture's streams open after the
/// fixture has ended. The helper returns what the fixture wrote, the run still reads as passed, and
/// the log says that the output may be cut.
#[test]
#[cfg(unix)]
fn a_process_that_a_fixture_leaves_holding_its_streams_does_not_hold_the_helper() {
    use kr_ipc::testing::account_launchd::run_fixture_within;

    let run = run_fixture_within(
        concat!(
            module_path!(),
            "::the_fixture_that_leaves_a_process_holding_its_streams"
        ),
        Duration::from_secs(120),
    );
    assert!(run.passed, "{}", run.log);
    assert!(run.log.contains("written before the end"), "{}", run.log);
    let last = run.log.lines().last().unwrap_or_default();
    assert!(last.contains("may be cut"), "{}", run.log);
}

#[test]
#[ignore = "run by a child of the case"]
#[cfg(unix)]
fn the_fixture_that_leaves_a_process_holding_its_streams() {
    use std::io::Write as _;

    let mut output = std::io::stdout().lock();
    output
        .write_all(b"written before the end\n")
        .expect("writes the output stream");
    output.flush().expect("flushes the output stream");
    drop(output);
    // The `sleep` keeps both streams of this program, which it inherits, after this program has
    // ended, and ends by itself. A `sleep` that does not start fails the fixture.
    let sleeper = std::process::Command::new("sleep")
        .arg("30")
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("starts sleep");
    drop(sleeper);
}

/// How the flood fixtures write: a chunk to each stream they flood, then a pause, until they have
/// written for `FLOOD_FOR`. That is at most some hundred MiB in all, and the fixture ends by itself:
/// a helper that does not end it, or does not read it, is shown by a case that fails, not by one
/// that stands. `FLOOD_SLACK` is how long after a flood's own time (the `how_long` that the fixture
/// is given: `FLOOD_FOR` for the endless ones, one second for the brief one) a write that waits at
/// a full pipe is given before the fixture ends its own process. It is long enough that a loaded
/// machine that stalls a right helper for some seconds does not end the fixture before the helper's
/// own bound does.
const FLOOD_CHUNK: usize = 16 * 1024;
const FLOOD_PAUSE: Duration = Duration::from_millis(1);
const FLOOD_FOR: Duration = Duration::from_secs(8);
const FLOOD_SLACK: Duration = Duration::from_secs(5);

/// The bound that the flood cases give a fixture, which is well under `FLOOD_FOR`, and how many
/// bytes of each stream they let the helper keep: far under what the fixture writes within the
/// bound.
const FLOOD_BOUND: Duration = Duration::from_secs(2);
const FLOOD_KEPT: usize = 256 * 1024;

/// The end of a log, a few lines of it cut short, for the message of a case whose log is a great
/// deal of one byte.
fn end_of(log: &str) -> String {
    log.lines()
        .rev()
        .take(3)
        .map(|line| line.chars().take(300).collect::<String>())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Floods the streams that are asked for for `how_long`, and ends this process when the flood has
/// not ended `FLOOD_SLACK` after that. The writing is a thread of its own: a write waits at a full
/// pipe for as long as the helper does not read it, and a fixture that looked at its clock only
/// between writes would wait there too, so that a helper that neither read nor ended it would hold
/// its case until the limit of the step that runs it. The main thread ends the process at the time
/// limit whatever the writer does. The fixture ends only itself: it signals no process.
fn flood(output: bool, error: bool, how_long: Duration) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        write_flood(output, error, how_long);
        let _ = done.send(());
    });
    match finished.recv_timeout(how_long + FLOOD_SLACK) {
        Ok(()) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => std::process::exit(3),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the thread that writes the flood ended without finishing it")
        }
    }
}

/// Writes `FLOOD_CHUNK` bytes to each stream that is asked for, and pauses, for `how_long`.
fn write_flood(output: bool, error: bool, how_long: Duration) {
    use std::io::Write as _;

    let (hashes, percents) = (vec![b'#'; FLOOD_CHUNK], vec![b'%'; FLOOD_CHUNK]);
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());
    let begun = std::time::Instant::now();
    while begun.elapsed() < how_long {
        if output {
            out.write_all(&hashes).expect("writes the output stream");
            out.flush().expect("flushes the output stream");
        }
        if error {
            err.write_all(&percents).expect("writes the error stream");
            err.flush().expect("flushes the error stream");
        }
        std::thread::sleep(FLOOD_PAUSE);
    }
}

/// A fixture that writes without end, to one stream and then to both, is ended at its bound: the
/// helper returns shortly after the bound, not when the fixture stops by itself, the run does not
/// pass, and the log keeps the limit of each stream and says that it cut the rest.
#[test]
fn a_fixture_that_writes_without_end_is_ended_at_its_bound_and_only_its_limit_is_kept() {
    use kr_ipc::testing::account_launchd::run_fixture_keeping;

    for (fixture, both) in [
        ("the_fixture_that_floods_the_output_stream", false),
        ("the_fixture_that_floods_both_streams", true),
    ] {
        let begun = std::time::Instant::now();
        let run = run_fixture_keeping(
            &format!("{}::{fixture}", module_path!()),
            FLOOD_BOUND,
            FLOOD_KEPT,
        );
        let took = begun.elapsed();
        let end = end_of(&run.log);
        assert!(
            took < FLOOD_BOUND + Duration::from_secs(3),
            "{fixture} was not ended at its bound: it took {took:?}: {end}"
        );
        assert!(!run.passed, "{fixture}: {end}");
        let last = run.log.lines().last().unwrap_or_default();
        assert!(
            last.contains(&format!("did not end within {FLOOD_BOUND:?}")),
            "{fixture}: {end}"
        );
        // The output stream also holds the few lines that the test program itself prints first.
        let hashes = run.log.matches('#').count();
        assert!(
            hashes <= FLOOD_KEPT && hashes + 256 > FLOOD_KEPT,
            "{fixture} kept {hashes} bytes of its output: {end}"
        );
        let percents = run.log.matches('%').count();
        assert_eq!(
            percents,
            if both { FLOOD_KEPT } else { 0 },
            "{fixture}: {end}"
        );
        assert!(
            run.log.contains(&format!(
                "the output of fixture {fixture} was cut at {FLOOD_KEPT} bytes"
            )),
            "{fixture}: {end}"
        );
    }
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_floods_the_output_stream() {
    flood(true, false, FLOOD_FOR);
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_floods_both_streams() {
    flood(true, true, FLOOD_FOR);
}

/// A fixture that writes far more than the limit to a stream and ends within its bound is not held
/// by the helper: it goes on reading what it drops, so the program ends by itself, the run passes,
/// and the log says that the stream was cut. The bound is the helper's own, and the case ends well
/// inside it.
#[test]
fn a_fixture_that_writes_far_past_the_limit_and_ends_in_time_is_not_held_and_passes() {
    use kr_ipc::testing::account_launchd::run_fixture_keeping;

    let bound = Duration::from_secs(5);
    let begun = std::time::Instant::now();
    let run = run_fixture_keeping(
        concat!(
            module_path!(),
            "::the_fixture_that_floods_the_error_stream_briefly"
        ),
        bound,
        FLOOD_KEPT,
    );
    let took = begun.elapsed();
    let end = end_of(&run.log);
    assert!(run.passed, "it took {took:?}: {end}");
    assert!(took < bound, "it took {took:?}: {end}");
    assert_eq!(run.log.matches('%').count(), FLOOD_KEPT, "{end}");
    assert!(
        run.log.contains(&format!(
            "the error output of fixture the_fixture_that_floods_the_error_stream_briefly was cut at {FLOOD_KEPT} bytes"
        )),
        "{end}"
    );
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_floods_the_error_stream_briefly() {
    flood(false, true, Duration::from_secs(1));
}

/// The runners that name no bound let a fixture run for five minutes, and the one that names a bound
/// lets it run for that one, so that a caller whose fixture needs longer names its own bound and no
/// other caller gets it.
#[test]
fn the_runners_give_a_fixture_five_minutes_and_the_runner_that_is_given_a_bound_uses_it() {
    use kr_ipc::testing::account_launchd::{
        run_fixture, run_fixture_as, run_fixture_with, run_fixture_within,
    };

    let fixture = concat!(module_path!(), "::the_fixture_that_ends_at_once");
    let default = Duration::from_secs(300);
    let program = std::env::current_exe().expect("this test program's path");
    let runs = [
        run_fixture(fixture, None),
        run_fixture_with(fixture, None, &[]),
        run_fixture_as(&program, fixture, &[]),
    ];
    for run in runs {
        assert!(run.passed, "{}", run.log);
        assert_eq!(run.bound, default);
    }
    let named = Duration::from_secs(7);
    let run = run_fixture_within(fixture, named);
    assert!(run.passed, "{}", run.log);
    assert_eq!(run.bound, named);
}

#[test]
#[ignore = "run by a child of the case"]
fn the_fixture_that_ends_at_once() {}
