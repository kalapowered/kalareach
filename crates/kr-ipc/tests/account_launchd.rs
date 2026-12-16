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

/// The text without its comments, each outside a literal: a line comment from `//` to the end of
/// its line, which keeps the line break, and a block comment from `/*` to its matching `*/`, which
/// nests as Rust's do and is replaced by one space. A literal ends at the end of its line. A block
/// comment that does not end takes the rest of the text, so a declaration after it is not read.
fn without_comments(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut code = String::new();
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut at = 0;
    while at < characters.len() {
        let here = characters[at];
        let next = characters.get(at + 1).copied();
        if depth > 0 {
            match (here, next) {
                ('/', Some('*')) => {
                    depth += 1;
                    at += 2;
                }
                ('*', Some('/')) => {
                    depth -= 1;
                    at += 2;
                    if depth == 0 {
                        code.push(' ');
                    }
                }
                _ => at += 1,
            }
        } else if quoted {
            code.push(here);
            at += 1;
            if here == '\\' {
                if let Some(escaped) = next {
                    code.push(escaped);
                    at += 1;
                }
            } else if here == '"' || here == '\n' {
                quoted = false;
            }
        } else if here == '/' && next == Some('/') {
            while at < characters.len() && characters[at] != '\n' {
                at += 1;
            }
        } else if here == '/' && next == Some('*') {
            depth = 1;
            at += 2;
        } else {
            quoted = here == '"';
            code.push(here);
            at += 1;
        }
    }
    code
}

/// The key identifiers that the generated trust file of the tester set holds: the elements of the
/// array of its one constant `TESTER_ROOT_KEYS`, each a literal of exactly 64 lowercase
/// hexadecimal digits between double quotes. Nothing of a line or a block comment is read, and
/// nothing outside the
/// array. An element that is not such a literal is an error, and so is an array with none: a
/// search with nothing to look for finds nothing in every program, so a file that names no
/// identifier never passes. No message says an identifier or an element, only where it stands.
fn tester_identifiers(text: &str) -> Result<Vec<String>, String> {
    let code = without_comments(text);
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

/// The four roles that the tester root file names, each with the key identifiers it lists.
const TESTER_ROLES: [&str; 4] = ["root", "targets", "snapshot", "timestamp"];

/// The key identifiers of every role of the tester root file, each with the name of its role: the
/// `keyids` of each of the four roles under `signed.roles`, each a string of exactly 64 lowercase
/// hexadecimal digits. A file that is not a document, one that names more or fewer than the four
/// roles or leaves one of them out, a role with no identifier and an element that is not an
/// identifier are errors. No message says an identifier or an element, only a role and where it
/// stands.
fn role_identifiers(text: &str) -> Result<Vec<(String, String)>, String> {
    let document: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| "the tester root file is not a JSON document".to_owned())?;
    let Some(roles) = document["signed"]["roles"].as_object() else {
        return Err("the tester root file names no roles".to_owned());
    };
    if roles.len() != TESTER_ROLES.len() {
        return Err(format!(
            "the tester root file names {} roles, and the four are {}",
            roles.len(),
            TESTER_ROLES.join(", ")
        ));
    }
    let mut found = Vec::new();
    for role in TESTER_ROLES {
        let Some(keyids) = roles
            .get(role)
            .and_then(|entry| entry["keyids"].as_array())
            .filter(|keyids| !keyids.is_empty())
        else {
            return Err(format!(
                "the tester root file lists no key identifier for the role {role}"
            ));
        };
        for (index, element) in keyids.iter().enumerate() {
            match element.as_str() {
                Some(digits)
                    if digits.len() == 64
                        && digits
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) =>
                {
                    found.push((role.to_owned(), digits.to_owned()));
                }
                _ => {
                    return Err(format!(
                        "element {} of the key identifiers of the role {role} is not 64 lowercase hexadecimal digits",
                        index + 1
                    ));
                }
            }
        }
    }
    Ok(found)
}

/// The roles of the identifiers in `found`, each once and in the order of the first, with their
/// count: a message that names a role and a count and no identifier.
fn count_and_roles(found: &[&(String, String)]) -> String {
    let mut roles: Vec<&str> = Vec::new();
    for (role, _) in found {
        if !roles.contains(&role.as_str()) {
            roles.push(role);
        }
    }
    format!("{} (roles: {})", found.len(), roles.join(", "))
}

/// The key identifiers of the tester root are in the programs built with the tester set and in no
/// program a release ships: each program of `held_tester` holds every identifier of every role,
/// which is what makes the search a search that can find, and no program of `shipped` holds one.
/// The identifiers and both lists are named, since an empty one searches nothing; no message says an
/// identifier's value, only how many and the roles they belong to.
fn the_tester_root_is_in_the_tester_build_only(
    identifiers: &[(String, String)],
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
    let total = identifiers.len();
    for program in held_tester {
        let lacking: Vec<&(String, String)> = identifiers
            .iter()
            .filter(|(_, identifier)| !holds(program, identifier))
            .collect();
        assert!(
            lacking.is_empty(),
            "{program} is built with the tester set and lacks {} of the {total} key identifiers of the tester root, so the search cannot find them",
            count_and_roles(&lacking)
        );
    }
    for program in shipped {
        let held: Vec<&(String, String)> = identifiers
            .iter()
            .filter(|(_, identifier)| holds(program, identifier))
            .collect();
        assert!(
            held.is_empty(),
            "{program} is a shipped program and holds {} of the {total} key identifiers of the tester root",
            count_and_roles(&held)
        );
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
fn failure_of(
    identifiers: &[(String, String)],
    held: &[String],
    shipped: &[String],
) -> Option<String> {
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

/// The reader takes nothing from a block comment either: a file whose only declaration of the
/// constant stands in one names none and fails, a declaration in one above the real declaration is
/// no second declaration, an identifier in one between the elements is not read, and a `//` inside
/// one does not end the line that the real declaration stands on after it. A `/*` inside a line
/// comment starts no block.
#[test]
fn the_tester_identifiers_take_nothing_from_a_block_comment() {
    let (good, commented) = ("ab".repeat(32), "01".repeat(32));
    let declaration =
        |digits: &str| format!("pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{digits}\",\n];\n");

    let only_in_a_block = format!("/*\n{}*/\n", declaration(&commented));
    assert!(
        tester_identifiers(&only_in_a_block).is_err(),
        "a file whose only declaration is in a block comment names no identifier"
    );
    let above = format!(
        "/* {} */\n{}",
        declaration(&commented).replace('\n', " "),
        declaration(&good)
    );
    assert_eq!(
        tester_identifiers(&above),
        Ok(vec![good.clone()]),
        "a declaration in a block comment above the real one is not read"
    );
    let between = format!(
        "pub const TESTER_ROOT_KEYS: &[&str] = &[\n    /* \"{commented}\", */ \"{good}\",\n];\n"
    );
    assert_eq!(
        tester_identifiers(&between),
        Ok(vec![good.clone()]),
        "an identifier in a block comment between elements is not read"
    );
    let nested = format!(
        "/* outer /* inner */ {} */\n{}",
        declaration(&commented).replace('\n', " "),
        declaration(&good)
    );
    assert_eq!(
        tester_identifiers(&nested),
        Ok(vec![good.clone()]),
        "a block comment inside a block comment ends with its own end"
    );
    let slashes_inside = format!("/* // */ pub const TESTER_ROOT_KEYS: &[&str] = &[\"{good}\"];\n");
    assert_eq!(
        tester_identifiers(&slashes_inside),
        Ok(vec![good.clone()]),
        "a double slash inside a block comment does not end the line after the comment"
    );
    let opener_in_a_line_comment = format!("// /*\n{}", declaration(&good));
    assert_eq!(
        tester_identifiers(&opener_in_a_line_comment),
        Ok(vec![good]),
        "a block opener inside a line comment starts no block"
    );
}

/// A comment marker inside a literal starts no comment, and a real comment after such a literal is
/// still left out. A `//` in a literal does not take the rest of its line, which holds the
/// declaration. A `/*` in a literal, also one after an escaped quote, opens no block that takes the
/// declaration. A literal left open ends at the end of its line, so a comment on the next line is a
/// comment. A literal with a `/*` between two elements is the second element, which is not an
/// identifier, and the error says which element it is.
#[test]
fn a_comment_marker_inside_a_literal_starts_no_comment_for_the_tester_identifiers() {
    let (good, commented) = ("ab".repeat(32), "01".repeat(32));

    let line_marker = format!(
        "const NOTE: &str = \"// not a comment\"; pub const TESTER_ROOT_KEYS: &[&str] = &[\"{good}\"];\n"
    );
    assert_eq!(
        tester_identifiers(&line_marker),
        Ok(vec![good.clone()]),
        "a double slash inside a literal does not take the rest of its line"
    );
    let block_marker = format!(
        "const BLOCK: &str = \"/* not a comment\";\n\
         const ESCAPED: &str = \"an escaped \\\" quote, then /* not a comment\";\n\
         pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{good}\", // \"{commented}\"\n    /* \"{commented}\", */\n];\n"
    );
    assert_eq!(
        tester_identifiers(&block_marker),
        Ok(vec![good.clone()]),
        "a block opener inside a literal, one after an escaped quote, and a real comment after them"
    );
    let left_open = format!(
        "const OPEN: &str = \"a quote left open\n\
         // pub const TESTER_ROOT_KEYS: &[&str] = &[\"{commented}\"];\n\
         pub const TESTER_ROOT_KEYS: &[&str] = &[\"{good}\"];\n"
    );
    assert_eq!(
        tester_identifiers(&left_open),
        Ok(vec![good.clone()]),
        "a literal left open ends at its line, so a line comment on the next line is left out"
    );
    let between = format!(
        "pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{good}\",\n    \"/*\",\n    \"{commented}\",\n];\n"
    );
    assert_eq!(
        tester_identifiers(&between),
        Err(
            "element 2 of TESTER_ROOT_KEYS is not a literal of 64 lowercase hexadecimal digits"
                .to_owned()
        ),
        "a block opener inside a literal between two elements is the second element"
    );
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

/// A root file with the roles given, each with its key identifiers.
fn root_file_of(roles: &[(&str, Vec<String>)]) -> String {
    let mut object = serde_json::Map::new();
    for (role, keyids) in roles {
        object.insert(
            (*role).to_owned(),
            serde_json::json!({ "keyids": keyids, "threshold": 1 }),
        );
    }
    serde_json::json!({ "signed": { "roles": object } }).to_string()
}

/// The reader of the tester root file takes the key identifiers of the four roles, in the order of
/// the roles and of each role's list, and fails with a message that says a role or a count and
/// never an identifier: a file that is no document, one with three or five roles or with another
/// name for one of the four, a role with no identifier, and an element that is not an identifier.
#[test]
fn the_role_identifiers_are_the_key_identifiers_of_the_four_roles_of_the_root_file() {
    let identifiers = four_made_up_identifiers();
    let mut roles: Vec<(&str, Vec<String>)> = identifiers
        .iter()
        .map(|(role, identifier)| (role.as_str(), vec![identifier.clone()]))
        .collect();
    assert_eq!(
        role_identifiers(&root_file_of(&roles)),
        Ok(identifiers.clone()),
        "the control: one identifier for each of the four roles"
    );

    let second = "23".repeat(32);
    roles[1].1.push(second.clone());
    let mut with_two = identifiers.clone();
    with_two.insert(2, ("targets".to_owned(), second));
    assert_eq!(
        role_identifiers(&root_file_of(&roles)),
        Ok(with_two),
        "a role with two identifiers gives both, after the role's first"
    );
    roles[1].1.pop();

    assert_eq!(
        role_identifiers("this is not a document"),
        Err("the tester root file is not a JSON document".to_owned())
    );
    assert_eq!(
        role_identifiers("{}"),
        Err("the tester root file names no roles".to_owned())
    );
    let mut fewer = roles.clone();
    fewer.pop();
    assert_eq!(
        role_identifiers(&root_file_of(&fewer)),
        Err(
            "the tester root file names 3 roles, and the four are root, targets, snapshot, timestamp"
                .to_owned()
        ),
        "a root file with three roles fails"
    );
    let mut more = roles.clone();
    more.push(("mirrors", vec!["45".repeat(32)]));
    assert_eq!(
        role_identifiers(&root_file_of(&more)),
        Err(
            "the tester root file names 5 roles, and the four are root, targets, snapshot, timestamp"
                .to_owned()
        ),
        "a root file with five roles fails"
    );
    let mut renamed = roles.clone();
    renamed[3].0 = "clock";
    assert_eq!(
        role_identifiers(&root_file_of(&renamed)),
        Err("the tester root file lists no key identifier for the role timestamp".to_owned()),
        "a root file with another name for one of the four roles fails"
    );
    let mut empty = roles.clone();
    empty[2].1.clear();
    assert_eq!(
        role_identifiers(&root_file_of(&empty)),
        Err("the tester root file lists no key identifier for the role snapshot".to_owned()),
        "a role with no identifier fails"
    );
    for bad in [
        "a".repeat(63),
        "AB".repeat(32),
        "xy".repeat(32),
        String::new(),
    ] {
        let mut bad_second = roles.clone();
        bad_second[1].1.push(bad);
        assert_eq!(
            role_identifiers(&root_file_of(&bad_second)),
            Err(
                "element 2 of the key identifiers of the role targets is not 64 lowercase hexadecimal digits"
                    .to_owned()
            ),
            "an element that is not an identifier fails the file and does not drop out of it"
        );
    }
    let number = r#"{"signed":{"roles":{"root":{"keyids":[7]},"targets":{"keyids":[]},"snapshot":{"keyids":[]},"timestamp":{"keyids":[]}}}}"#;
    assert_eq!(
        role_identifiers(number),
        Err("element 1 of the key identifiers of the role root is not 64 lowercase hexadecimal digits".to_owned()),
        "an element that is no string fails"
    );
}

/// The root file that the tester bundle carries lists a key identifier for each of its four roles,
/// which is what the check of the tester root searches for. A failure says a role and a count.
#[test]
fn the_committed_tester_root_file_lists_a_key_identifier_for_each_of_its_four_roles() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bundled-plugins-tester/metadata/root.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("the tester root file cannot be read: {error}"));
    let found = role_identifiers(&text).unwrap_or_else(|error| panic!("{error}"));
    for role in TESTER_ROLES {
        let count = found.iter().filter(|(named, _)| named == role).count();
        assert!(
            count >= 1,
            "the tester root file lists {count} key identifiers for the role {role}"
        );
    }
}

/// One made-up identifier for each of the four roles of the tester root file, in the order of
/// [`TESTER_ROLES`]. No case holds an identifier of the product.
fn four_made_up_identifiers() -> Vec<(String, String)> {
    TESTER_ROLES
        .iter()
        .zip(["ab", "01", "cd", "ef"])
        .map(|(role, digits)| ((*role).to_owned(), digits.repeat(32)))
        .collect()
}

/// The bytes of a program that holds each of the `identifiers`.
fn holding(identifiers: &[(String, String)]) -> String {
    identifiers
        .iter()
        .map(|(_, identifier)| format!("code {identifier} "))
        .collect()
}

/// The check passes where the program built with the tester set holds every identifier of the four
/// roles and the shipped program holds none.
#[test]
fn the_tester_root_check_passes_where_the_tester_build_alone_holds_it() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = four_made_up_identifiers();
    let tester = place_program(folder.path(), "tester", holding(&identifiers).as_bytes());
    let shipped = place_program(folder.path(), "shipped", b"code that names no identifier");
    assert_eq!(
        failure_of(&identifiers, &[tester], &[shipped]),
        None,
        "the tester build holds the four identifiers and the shipped program none"
    );
}

/// A shipped program that holds the key identifier of any role fails the check, the root's and each
/// of the others': a shipped program that held only the targets', the snapshot's or the timestamp's
/// would carry a key of the tester catalogue.
#[test]
fn a_shipped_program_that_holds_an_identifier_that_is_not_the_roots_fails_the_check() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = four_made_up_identifiers();
    let tester = [place_program(
        folder.path(),
        "tester",
        holding(&identifiers).as_bytes(),
    )];
    for (role, identifier) in &identifiers {
        let shipped = [place_program(
            folder.path(),
            &format!("shipped-with-{role}"),
            format!("code {identifier} code").as_bytes(),
        )];
        assert_eq!(
            failure_of(&identifiers, &tester, &shipped),
            Some(format!(
                "{} is a shipped program and holds 1 (roles: {role}) of the 4 key identifiers of the tester root",
                shipped[0]
            )),
            "a shipped program that holds the identifier of the {role} role fails the check"
        );
    }
}

/// A program built with the tester set that lacks the key identifier of any role fails the check,
/// the root's and each of the others': the search that cannot find one cannot show that no shipped
/// program holds it.
#[test]
fn a_tester_build_that_lacks_an_identifier_that_is_not_the_roots_fails_the_check() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = four_made_up_identifiers();
    let shipped = [place_program(
        folder.path(),
        "shipped",
        b"code that names no identifier",
    )];
    for (role, _) in &identifiers {
        let kept: Vec<(String, String)> = identifiers
            .iter()
            .filter(|(other, _)| other != role)
            .cloned()
            .collect();
        let tester = [place_program(
            folder.path(),
            &format!("tester-without-{role}"),
            holding(&kept).as_bytes(),
        )];
        assert_eq!(
            failure_of(&identifiers, &tester, &shipped),
            Some(format!(
                "{} is built with the tester set and lacks 1 (roles: {role}) of the 4 key identifiers of the tester root, so the search cannot find them",
                tester[0]
            )),
            "a tester build that lacks the identifier of the {role} role fails the search"
        );
    }
}

/// The check fails where it cannot find what it looks for or where it finds it in the wrong
/// place: a program built with the tester set that lacks identifiers, a shipped program that holds
/// one, no identifier to look for, and no program of one kind. A message says a count and the roles,
/// never an identifier.
#[test]
fn the_tester_root_check_fails_where_the_search_cannot_find_it_or_finds_it_in_a_shipped_program() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let identifiers = four_made_up_identifiers();
    let holds_all = [place_program(
        folder.path(),
        "holds-all",
        holding(&identifiers).as_bytes(),
    )];
    let holds_one = [place_program(
        folder.path(),
        "holds-one",
        identifiers[0].1.as_bytes(),
    )];
    let holds_none = [place_program(
        folder.path(),
        "holds-none",
        b"code that names none",
    )];
    let said = failure_of;

    assert_eq!(
        said(&identifiers, &holds_all, &holds_none),
        None,
        "the control: the tester build holds all four and the shipped program none"
    );
    assert_eq!(
        said(&identifiers, &holds_one, &holds_none),
        Some(format!(
            "{} is built with the tester set and lacks 3 (roles: targets, snapshot, timestamp) of the 4 key identifiers of the tester root, so the search cannot find them",
            holds_one[0]
        )),
        "a tester build that lacks three identifiers fails the search"
    );
    assert_eq!(
        said(&identifiers, &holds_all, &holds_one),
        Some(format!(
            "{} is a shipped program and holds 1 (roles: root) of the 4 key identifiers of the tester root",
            holds_one[0]
        )),
        "a shipped program that holds one identifier fails the check"
    );
    assert_eq!(
        said(&[], &holds_all, &holds_none).as_deref(),
        Some("the tester root names the identifiers to look for"),
        "no identifier to look for fails the check"
    );
    assert_eq!(
        said(&identifiers, &[], &holds_none).as_deref(),
        Some("programs of both kinds are named"),
        "no program built with the tester set fails the check"
    );
    assert_eq!(
        said(&identifiers, &holds_all, &[]).as_deref(),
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
/// The control daemon built with the tester set holds the key identifier of every role of the tester
/// root file, read from that file at test time, and the root's identifiers that the generated trust
/// file names; no shipped program holds any of them. The gate names the daemon in
/// `KR_SHIPPED_TESTER_HELD`. The search cannot show that a shipped program lacks the two tester
/// packages' files: they equal the development bundle's byte for byte, so a shipped program holds
/// them too. The identifiers are what only the tester bundle's metadata and the generated trust file
/// carry.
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
    // The workspace build also includes the fault harness, which enables worker testing.
    // Neither it nor the separately built worker may contain the paste fixtures.
    let workers: Vec<_> = shipped
        .iter()
        .filter(|path| {
            std::path::Path::new(path)
                .file_stem()
                .is_some_and(|name| name == "kr-worker")
        })
        .collect();
    assert_eq!(workers.len(), 2, "check both builds of the worker");
    for worker in workers {
        for fixture in [
            "record_wait_during_paste_for_test",
            "record_test_wait",
            "scripted_paste",
        ] {
            assert!(!holds(worker, fixture), "{worker} contains {fixture}");
        }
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bundled-plugins-tester/metadata/root.json");
    let root = std::fs::read_to_string(&root)
        .unwrap_or_else(|error| panic!("the tester root file cannot be read: {error}"));
    // The gate's own run alone covers how this list is assembled from the two files.
    let mut identifiers = role_identifiers(&root).unwrap_or_else(|error| panic!("{error}"));
    identifiers.extend(
        tester_identifiers(&text)
            .unwrap_or_else(|error| panic!("{error}"))
            .into_iter()
            .map(|identifier| ("root".to_owned(), identifier)),
    );
    identifiers.sort();
    identifiers.dedup();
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
