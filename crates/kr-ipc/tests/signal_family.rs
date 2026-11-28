//! The calls of the signal family in this crate's product code.
//!
//! The family is every call that sends a signal to a number or tests a number with the signal 0.
//! The product code of this crate holds exactly five: the two raw sends of `signal/send.rs`; in
//! `signal/leader.rs` the raw question whether a number leads its thread group, which carries the
//! literal signal 0, and the library's existence test, which has no signal argument; and the same
//! existence test in `identity.rs`, in the function that says whether a process is held by
//! anybody. This program reads the text of every product file of the crate and holds exactly those
//! five calls, each in its own function. For the raw question it holds that the last argument is
//! the single token `0`, and that it stands in one function, with the existence test, that takes a
//! number and no signal. A call anywhere else in the product code, a call that is not there, a zero
//! that has become a name or another number, and a signal argument in the function of the
//! questions each fail the case, and the samples at the end show each of them.
//!
//! The reading is by tokens (`tests/support/source_scan.rs`): a call that is made through a
//! `use ... as` name, a macro, a string built from parts or a function pointer is not seen. A call
//! in an item that only a test build compiles (`#[cfg(test)]`) is read too, since a test that
//! sends a signal is a send: it is not one of the five, and each such call is listed in
//! `TEST_CALLS` by file, function, name and count, as test code. A send through a handle
//! (`pidfd_send_signal`) is not in the family: it is not a signal sent by a number. A call with an
//! empty turbofish (`killpg::<>(..)`) or in parentheses is not seen either.
//!
//! The scan reads each `.rs` file under `src` and follows no declaration, so a file that a `path`
//! attribute or an `include!` call moves or adds, and a module that macro tokens declare, fail the
//! case by the file's name. It trusts `test` to be off in a product build: a build that is given
//! `--cfg test` (a flag, or a `rustc-cfg` line of a build script) compiles the code after
//! `#[cfg(test)]` as product code, and this scan reads it as test code. It reads the source of this
//! crate only: no scan checks a send outside it, in product code or in test code.

#[path = "support/source_scan.rs"]
mod source_scan;

use std::collections::BTreeMap;
use std::path::Path;

use source_scan::{Kind, Reading, Token, closing, functions, parsed};

/// The words that name a call which can send a signal to a number, when a `(` follows.
const CALLS: [&str; 8] = [
    "kill_process",
    "kill_process_group",
    "kill_current_process_group",
    "test_kill_process",
    "test_kill_process_group",
    "killpg",
    "sigqueue",
    "tgkill",
];

/// The words that name a system call which sends a signal, when `syscall(` takes them first.
const SYSTEM_CALLS: [&str; 6] = [
    "SYS_kill",
    "SYS_tkill",
    "SYS_tgkill",
    "SYS_rt_sigqueueinfo",
    "SYS_rt_tgsigqueueinfo",
    "SYS_pidfd_send_signal",
];

/// The five calls: file under `src`, function, name, and whether the last argument is the literal
/// signal 0.
const PINNED: [(&str, &str, &str, bool); 5] = [
    ("identity.rs", "held", "test_kill_process", false),
    (
        "signal/send.rs",
        "real_group_send",
        "kill_process_group",
        false,
    ),
    ("signal/send.rs", "real_process_send", "kill_process", false),
    ("signal/leader.rs", "leads_live", "SYS_tgkill", true),
    ("signal/leader.rs", "leads_live", "test_kill_process", false),
];

/// The calls that stand in items only a test build compiles, as file under `src`, function, name
/// and count. Each is test code: it sends no signal in a product program.
const TEST_CALLS: [(&str, &str, &str, usize); 1] = [("testing.rs", "run_again", "kill_process", 1)];

/// The file and function of the two questions.
const QUESTIONS: (&str, &str) = ("signal/leader.rs", "leads_live");

/// One call of the family that was found.
#[derive(Debug)]
struct Found {
    file: String,
    function: String,
    name: String,
    line: usize,
    last_argument: Vec<String>,
    /// Whether the call stands in an item that only a test build compiles.
    in_test: bool,
}

fn rendered(token: &Token) -> String {
    match &token.kind {
        Kind::Word(word) => word.clone(),
        Kind::Punct(mark) => mark.to_string(),
        Kind::Literal(_) => "\"\"".to_owned(),
    }
}

/// The arguments of the call whose `(` is `tokens[open]`, each as its tokens.
fn arguments(tokens: &[Token], open: usize) -> Vec<Vec<String>> {
    let close = closing(tokens, open);
    let mut found: Vec<Vec<String>> = vec![Vec::new()];
    let mut depth = 0_usize;
    for token in &tokens[open + 1..close] {
        match token.kind {
            Kind::Punct('(' | '[' | '{') => depth += 1,
            Kind::Punct(')' | ']' | '}') => depth = depth.saturating_sub(1),
            Kind::Punct(',') if depth == 0 => {
                found.push(Vec::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = found.last_mut() {
            last.push(rendered(token));
        }
    }
    if found.last().is_some_and(Vec::is_empty) {
        found.pop();
    }
    found
}

/// The calls of the family in `text`, a file called `file`, the ones in test items marked.
fn family_calls(file: &str, text: &str) -> Vec<Found> {
    let reading = parsed(file, text);
    let (tokens, in_tests) = (&reading.tokens, &reading.in_test);
    let stands_in = functions(tokens);
    let mut found = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        let Some(word) = token.word() else {
            continue;
        };
        let call_follows = tokens.get(at + 1).is_some_and(|next| next.is_punct('('));
        let after_fn = at > 0 && tokens[at - 1].is_word("fn");
        let after_libc = at >= 3
            && tokens[at - 3].is_word("libc")
            && tokens[at - 2].is_punct(':')
            && tokens[at - 1].is_punct(':');
        let (name, open) = if CALLS.contains(&word) && call_follows && !after_fn {
            (word.to_owned(), Some(at + 1))
        } else if word == "kill" && call_follows && after_libc {
            ("libc::kill".to_owned(), Some(at + 1))
        } else if SYSTEM_CALLS.contains(&word) {
            // `syscall(libc::SYS_...` or `syscall(SYS_...`: the `(` before the name.
            let from = if after_libc { at - 3 } else { at };
            let open = from
                .checked_sub(1)
                .filter(|&open| tokens[open].is_punct('('));
            let named = open
                .and_then(|open| open.checked_sub(1))
                .is_some_and(|name| tokens[name].is_word("syscall"));
            (word.to_owned(), open.filter(|_| named))
        } else {
            continue;
        };
        let last_argument = open
            .and_then(|open| arguments(tokens, open).pop())
            .unwrap_or_default();
        found.push(Found {
            file: file.to_owned(),
            function: stands_in[at].clone().unwrap_or_else(|| "-".to_owned()),
            name,
            line: token.line,
            last_argument,
            in_test: in_tests[at],
        });
    }
    found
}

/// The first form in a file that makes the scan read less than the crate's source, in words: a
/// module or a `path` attribute that the reading can not place, an `include!` call and a `path`
/// attribute. The scan reads each `.rs` file under `src` and follows no declaration, so a file
/// that a declaration moves or adds would be read wrongly or not at all.
fn unfollowed(reading: &Reading) -> Option<String> {
    if let Some(first) = reading.refusals.first() {
        return Some(first.clone());
    }
    if let Some(line) = reading.includes.first() {
        return Some(format!(
            "line {line}: an include! call, whose file is not read"
        ));
    }
    (reading.paths > 0).then(|| "a path attribute, whose file is not followed".to_owned())
}

/// What is wrong with the files `files` (a path under `src` and its text), as sentences; none when
/// they hold exactly the pinned calls in product code and exactly the calls of `listed` in test
/// code.
fn problems(files: &[(String, String)], listed: &[(&str, &str, &str, usize)]) -> Vec<String> {
    let mut wrong: Vec<String> = files
        .iter()
        .filter_map(|(file, text)| {
            unfollowed(&parsed(file, text)).map(|form| format!("{file}: {form}"))
        })
        .collect();
    let found: Vec<Found> = files
        .iter()
        .flat_map(|(file, text)| family_calls(file, text))
        .collect();
    let (in_tests, found): (Vec<Found>, Vec<Found>) =
        found.into_iter().partition(|call| call.in_test);
    for call in &found {
        let pinned = PINNED.iter().find(|(file, function, name, _)| {
            *file == call.file && *function == call.function && *name == call.name
        });
        match pinned {
            None => wrong.push(format!(
                "{} calls {} in {} at line {}: no such call is pinned",
                call.file, call.name, call.function, call.line
            )),
            Some((_, _, _, true)) if call.last_argument != ["0"] => wrong.push(format!(
                "{} line {}: the last argument of {} is `{}`, not the literal 0",
                call.file,
                call.line,
                call.name,
                call.last_argument.concat()
            )),
            Some(_) => {}
        }
    }
    for (file, function, name, _) in PINNED {
        let count = found
            .iter()
            .filter(|call| call.file == file && call.function == function && call.name == name)
            .count();
        if count != 1 {
            wrong.push(format!(
                "{file} holds {count} calls of {name} in {function}, and one is pinned"
            ));
        }
    }
    // The calls in test code: each is listed with its count, and each listed one is there.
    let mut counted: BTreeMap<(&str, &str, &str), (usize, usize)> = BTreeMap::new();
    for call in &in_tests {
        let key = (
            call.file.as_str(),
            call.function.as_str(),
            call.name.as_str(),
        );
        counted.entry(key).or_insert((0, call.line)).0 += 1;
    }
    for (&(file, function, name), &(count, line)) in &counted {
        match listed
            .iter()
            .find(|entry| (entry.0, entry.1, entry.2) == (file, function, name))
        {
            None => wrong.push(format!(
                "{file} calls {name} in {function} at line {line} in test code: it is not listed"
            )),
            Some(entry) if entry.3 != count => wrong.push(format!(
                "{file} calls {name} {count} times in {function} in test code, and the list says {}",
                entry.3
            )),
            Some(_) => {}
        }
    }
    for &(file, function, name, _) in listed {
        if !counted.contains_key(&(file, function, name)) {
            wrong.push(format!(
                "{file} lists a call of {name} in {function} in test code, and there is none"
            ));
        }
    }
    for (file, text) in files.iter().filter(|(file, _)| file == QUESTIONS.0) {
        let reading = parsed(file, text);
        let (tokens, in_tests) = (&reading.tokens, &reading.in_test);
        let Some(at) = tokens.windows(2).enumerate().position(|(at, pair)| {
            !in_tests[at] && pair[0].is_word("fn") && pair[1].is_word(QUESTIONS.1)
        }) else {
            wrong.push(format!("{file} has no function {}", QUESTIONS.1));
            continue;
        };
        let parameters = arguments(tokens, at + 2);
        if parameters.len() != 1 || parameters.concat().iter().any(|word| word == "Signal") {
            wrong.push(format!(
                "{file}: {} takes {} parameters and must take one number and no signal",
                QUESTIONS.1,
                parameters.len()
            ));
        }
    }
    wrong
}

/// The product files of this crate: each `.rs` file under `src`, by its path from there.
fn product_files() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    source_scan::rust_files(&root)
        .expect("the product directory reads")
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(&root)
                .expect("a file of src")
                .to_string_lossy()
                .into_owned();
            let text = std::fs::read_to_string(&path).expect("a source file reads");
            (name, text)
        })
        .collect()
}

#[test]
fn the_product_code_holds_exactly_the_five_calls_of_the_signal_family() {
    let wrong = problems(&product_files(), &TEST_CALLS);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const SEND: &str = r"
fn real_group_send(number: i32, signal: Signal) -> Result<()> { kill_process_group(pid, signal) }
fn real_process_send(number: i32, signal: Signal) -> Result<()> { kill_process(pid, signal) }
";

const LEADER: &str = r"
pub(super) fn leads_live(number: i32) -> Leads {
    classify(
        answered(unsafe { libc::syscall(libc::SYS_tgkill, n, n, 0) }),
        || test_kill_process(pid),
    )
}
";

const HELD: &str = r"
fn held(pid: u32) -> Held { match rustix::process::test_kill_process(number) { Ok(()) => Held::Somebody } }
";

fn sample(send: &str, leader: &str, others: &[(&str, &str)]) -> Vec<String> {
    listed_sample(send, leader, others, &[])
}

fn listed_sample(
    send: &str,
    leader: &str,
    others: &[(&str, &str)],
    listed: &[(&str, &str, &str, usize)],
) -> Vec<String> {
    let mut files = vec![
        ("identity.rs".to_owned(), HELD.to_owned()),
        ("signal/send.rs".to_owned(), send.to_owned()),
        ("signal/leader.rs".to_owned(), leader.to_owned()),
    ];
    files.extend(
        others
            .iter()
            .map(|(file, text)| ((*file).to_owned(), (*text).to_owned())),
    );
    problems(&files, listed)
}

/// A `#[cfg(test)]` attribute marks the code that it owns: an item, or a member of an impl or a
/// trait. On any other node its text counts as product code, and so does the code after that
/// node. Each sample holds one send in the function `target` and says whether it is test code.
#[test]
fn a_test_attribute_marks_only_the_code_that_it_owns() {
    let samples = [
        (
            "struct S { #[cfg(test)] f: u8 }\nimpl S { fn target() { killpg(1, 2); } }",
            false,
        ),
        ("#[cfg(test)] fn target(a: [u8; 4]) { killpg(1, 2); }", true),
        (
            "fn target(#[cfg(test)] a: [u8; 4]) { killpg(1, 2); }",
            false,
        ),
        ("fn target(#[cfg(test)] a: u8) { killpg(1, 2); }", false),
        (
            "fn target() { let s = S { #[cfg(test)] a: killpg(1, 2), b: 1 }; }",
            false,
        ),
        (
            "fn target(x: u8) { match x { #[cfg(test)] 0 => killpg(1, 2), _ => {} } }",
            false,
        ),
        ("fn target() { #[cfg(test)] killpg(1, 2); }", false),
        (
            "#[cfg_attr(feature = \"testing\", cfg(test))] fn target() { killpg(1, 2); }",
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (text, test_code) in samples {
        let found = family_calls("x.rs", text);
        if found.len() != 1 || found[0].in_test != test_code {
            wrong.push(format!(
                "{text}: {} calls found, and the sample says test code is {test_code}",
                found.len()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The pinned text passes, and each change that the case exists to refuse is refused: a zero that
/// became a name, another number or a typed number, a signal argument, a sixth call anywhere else,
/// a call that moved or was removed. A call that stands in a comment or in a string is not counted;
/// a call in a test item is counted apart, and is refused unless the list names it with its count.
#[test]
fn each_refusal_of_the_scan_is_shown_on_a_sample() {
    assert_eq!(sample(SEND, LEADER, &[]), Vec::<String>::new());
    let refused = |wrong: Vec<String>, word: &str| {
        assert!(
            wrong.iter().any(|line| line.contains(word)),
            "expected `{word}` in {wrong:?}"
        );
    };
    for changed in ["signal", "1", "0_i32", "libc::SIGKILL", "-1"] {
        refused(
            sample(
                SEND,
                &LEADER.replace("n, n, 0)", &format!("n, n, {changed})")),
                &[],
            ),
            "not the literal 0",
        );
    }
    refused(
        sample(
            SEND,
            &LEADER.replace("(number: i32)", "(number: i32, signal: Signal)"),
            &[],
        ),
        "takes 2 parameters",
    );
    refused(
        sample(SEND, &LEADER.replace("leads_live", "leads_else"), &[]),
        "has no function",
    );
    refused(
        sample(
            SEND,
            LEADER,
            &[("other.rs", "fn again() { kill_process(pid, signal) }")],
        ),
        "no such call is pinned",
    );
    refused(
        sample(
            SEND,
            LEADER,
            &[("other.rs", "fn again() { libc::kill(pid, 0) }")],
        ),
        "no such call is pinned",
    );
    // A raw identifier is read as its plain name.
    for raw in [
        "fn again() { libc::r#kill(pid, 9) }",
        "fn again() { r#kill_process(pid, signal) }",
        "fn again() { unsafe { libc::syscall(libc::r#SYS_tgkill, n, n, 9) } }",
    ] {
        refused(
            sample(SEND, LEADER, &[("other.rs", raw)]),
            "no such call is pinned",
        );
    }
    refused(
        sample(
            SEND,
            &LEADER.replace("test_kill_process(pid)", "libc::kill(number, 0)"),
            &[],
        ),
        "holds 0 calls of test_kill_process",
    );
    refused(
        sample(
            SEND,
            LEADER,
            &[(
                "other.rs",
                "fn again() { rustix::process::test_kill_process_group(pid) }",
            )],
        ),
        "no such call is pinned",
    );
    refused(
        sample(SEND.replace("kill_process(", "stop(").as_str(), LEADER, &[]),
        "holds 0 calls of kill_process",
    );
    refused(
        sample(SEND, &LEADER.replace("leads_live", "leads_else"), &[]),
        "no such call is pinned",
    );
    // A form that makes the scan read less than the crate's source is refused by the file's name.
    for (text, form) in [
        (
            "#[path = \"elsewhere.rs\"] mod elsewhere;",
            "a path attribute, whose file",
        ),
        ("include!(\"elsewhere.rs\");", "an include! call"),
        ("fn a() { include!(\"elsewhere.rs\"); }", "an include! call"),
        ("m! { mod hidden; }", "a module declaration inside tokens"),
        (
            "#[path = \"x.rs\"] fn f() {} mod other;",
            "path attribute(s) that are not exactly",
        ),
    ] {
        let wrong = sample(SEND, LEADER, &[("other.rs", text)]);
        assert!(
            wrong
                .iter()
                .any(|line| line.starts_with("other.rs: ") && line.contains(form)),
            "expected `{form}` of other.rs in {wrong:?}"
        );
    }
    let quiet = [(
        "other.rs",
        r#"
// kill_process(pid, signal)
fn text() -> &'static str { "kill_process(pid, signal)" }
#[cfg(not(test))]
fn again() -> &'static str { "no call" }
"#,
    )];
    assert_eq!(sample(SEND, LEADER, &quiet), Vec::<String>::new());
    // A call in an item that only a test build compiles is read: it is refused unless the list
    // names it with its count, and a name in the list that has no call is refused.
    let tests = [(
        "other.rs",
        "#[cfg(test)]\nmod tests { fn sends() { kill_process(pid, signal); kill_process(a, b) } }",
    )];
    refused(
        sample(SEND, LEADER, &tests),
        "in test code: it is not listed",
    );
    let listed = [("other.rs", "sends", "kill_process", 2)];
    assert_eq!(
        listed_sample(SEND, LEADER, &tests, &listed),
        Vec::<String>::new()
    );
    refused(
        listed_sample(
            SEND,
            LEADER,
            &tests,
            &[("other.rs", "sends", "kill_process", 1)],
        ),
        "2 times in sends in test code, and the list says 1",
    );
    refused(
        listed_sample(SEND, LEADER, &[], &listed),
        "lists a call of kill_process in sends in test code, and there is none",
    );
    // The pinned counts are of product code only: a pinned call in a test item does not count, and
    // the same call in a test item and in a product item are two things.
    refused(
        listed_sample(
            SEND,
            LEADER,
            &[(
                "signal/send.rs",
                "#[cfg(test)] fn real_process_send() { kill_process(pid, signal) }",
            )],
            &[],
        ),
        "in test code: it is not listed",
    );
}
