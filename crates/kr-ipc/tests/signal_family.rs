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
//! The reading is lexical (`tests/support/source_scan.rs`): a call that is made through a
//! `use ... as` name, a macro, a string built from parts or a function pointer is not seen. A
//! call that a test build alone compiles in (a `#[cfg(test)]` item) is not product code and is not
//! counted. A send through a handle (`pidfd_send_signal`) is not in the family: it is not a signal
//! sent by a number.

#[path = "support/source_scan.rs"]
mod source_scan;

use std::path::Path;

use source_scan::{Kind, Token, closing, functions, product_tokens};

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

/// The calls of the family in the product code of `text`, a file called `file`.
fn family_calls(file: &str, text: &str) -> Vec<Found> {
    let tokens = product_tokens(file, text);
    let stands_in = functions(&tokens);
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
            .and_then(|open| arguments(&tokens, open).pop())
            .unwrap_or_default();
        found.push(Found {
            file: file.to_owned(),
            function: stands_in[at].clone().unwrap_or_else(|| "-".to_owned()),
            name,
            line: token.line,
            last_argument,
        });
    }
    found
}

/// What is wrong with the product files `files` (a path under `src` and its text), as sentences;
/// none when they hold exactly the pinned calls.
fn problems(files: &[(String, String)]) -> Vec<String> {
    let found: Vec<Found> = files
        .iter()
        .flat_map(|(file, text)| family_calls(file, text))
        .collect();
    let mut wrong = Vec::new();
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
    for (file, text) in files.iter().filter(|(file, _)| file == QUESTIONS.0) {
        let tokens = product_tokens(file, text);
        let Some(at) = tokens
            .windows(2)
            .position(|pair| pair[0].is_word("fn") && pair[1].is_word(QUESTIONS.1))
        else {
            wrong.push(format!("{file} has no function {}", QUESTIONS.1));
            continue;
        };
        let parameters = arguments(&tokens, at + 2);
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
    let wrong = problems(&product_files());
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
    problems(&files)
}

/// The pinned text passes, and each change that the case exists to refuse is refused: a zero that
/// became a name, another number or a typed number, a signal argument, a sixth call anywhere else,
/// a call that moved or was removed. A call that stands in a comment, in a string or in a test item
/// is not counted.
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
    let quiet = [(
        "other.rs",
        r#"
// kill_process(pid, signal)
fn text() -> &'static str { "kill_process(pid, signal)" }
#[cfg(test)]
mod tests { fn sends() { kill_process(pid, signal) } }
"#,
    )];
    assert_eq!(sample(SEND, LEADER, &quiet), Vec::<String>::new());
}
