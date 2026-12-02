//! The order stamp a question is made with: where it is read, when it is read, and what the ledger
//! keeps of it.
//!
//! A question's record carries a reading of the host's order counter that the worker takes before
//! it makes the record. These cases show that the reading is taken once, by one function, before
//! the ledger holds anything of the question and before the worker reads any other clock for the
//! request; that it is read from the order counter before the continuous clock; and that the
//! ledger writes it into the same row as the question's creation, and into no other row.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kr_ipc::client::LocalClient;
use kr_ipc::clock::SharedClock;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActorId, BuildId, ConnectionId, ControllerGeneration, EnvironmentId, SessionEpoch,
    SessionId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::question::{
    QuestionAnswer, QuestionAnswerParams, QuestionCancelParams, QuestionCreateParams,
    QuestionEventKind, QuestionKind,
};
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::journal::Journal;
use kr_worker::questions::{Now, Questions, VerifiedSource};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use kr_worker::testing::{ORDER_STAMP_BOOT_EPOCH, order_stamp};

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn now(utc_ms: u64) -> Now {
    Now {
        utc_ms: TimestampMs::new(utc_ms),
        boot_ms: utc_ms,
    }
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([5; 16]))
}

fn source() -> VerifiedSource {
    VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: false,
        connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
    }
}

fn ask(request_id: &str) -> QuestionCreateParams {
    QuestionCreateParams {
        session_id: session(),
        request_id: request_id.to_owned(),
        agent_name: Nullable::some("kr-test-agent".to_owned()),
        context: "The build finished with two failing tests.".to_owned(),
        question: "Push the branch anyway?".to_owned(),
        kind: QuestionKind::Confirm,
        choices: Vec::new(),
        requested_expiry_ms: Nullable::null(),
        wait_ms: Nullable::null(),
    }
}

/// What a journal says about the stamp of one question transition: the boot's identity and the
/// reading, or nothing.
fn held(journal: &Journal, sequence: u64) -> Option<(u64, u64)> {
    journal
        .question_event_evidence(sequence)
        .expect("the journal reads the row")
        .map(|evidence| (evidence.boot_epoch(), evidence.boot_ms()))
}

/// Whether the two evidence cells of one question transition are SQL NULL, read from the file
/// through a connection that writes nothing.
fn null_cells(path: &Path, sequence: u64) -> (bool, bool) {
    let connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("the journal's file opens");
    connection
        .query_row(
            "SELECT produced_boot_epoch IS NULL, produced_boot_ms IS NULL
             FROM question_events WHERE sequence = ?1",
            [i64::try_from(sequence).expect("a sequence that fits")],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
        )
        .expect("the row is in the feed")
}

// One function makes a stamp, and the question's site calls it once.

/// The part of a source file that ships: all of it but the bodies of its test modules, which may
/// stand anywhere in a file with shipped items after them. A module that is declared and kept in a
/// file of its own has no body here, and a body ends at the next closing brace in the first
/// column, where the formatter puts the end of a module.
fn production_part(text: &str) -> String {
    const OPEN: &str = "\n#[cfg(test)]\nmod ";
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        kept.push_str(&rest[..at]);
        let module = &rest[at + OPEN.len()..];
        rest = match module.find(['{', ';']) {
            Some(head) if module[head..].starts_with('{') => module[head..]
                .find("\n}\n")
                .map_or("", |end| &module[head + end + "\n}".len()..]),
            Some(head) => &module[head + 1..],
            None => "",
        };
    }
    kept.push_str(rest);
    kept
}

/// How many times `text` builds a stamp with a struct literal outside of a definition or an
/// implementation header.
fn stamp_literals(text: &str) -> usize {
    const OPEN: &str = "OrderStamp {";
    let production = production_part(text);
    production
        .match_indices(OPEN)
        .filter(|&(at, _)| {
            let before = production[..at].trim_end();
            if before.ends_with("struct") || before.ends_with("impl") {
                return false;
            }
            // A literal names a field next: `OrderStamp { boot_ms: ..` or `OrderStamp { boot_ms }`.
            let rest = production[at + OPEN.len()..].trim_start();
            let name = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            name > 0
                && matches!(
                    rest[name..].trim_start().chars().next(),
                    Some(':' | ',' | '}')
                )
        })
        .count()
}

/// How many times the shipped part of `text` takes a stamp.
fn stamp_calls(text: &str) -> usize {
    production_part(text).matches(".stamp()").count()
}

/// How many trait implementations for the stamp the shipped text holds: each header
/// `impl .. for <path>OrderStamp`, wherever it wraps, counted by the last segment of the type's
/// path. A type alias of the stamp and a derive that wraps over several lines are not seen.
fn trait_implementations(production: &str) -> usize {
    production
        .match_indices("impl")
        .filter(|&(at, _)| {
            // The keyword, and not the end of a longer word.
            let word_before = production[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            let next = production[at + "impl".len()..].chars().next();
            !word_before && next.is_some_and(|c| c.is_whitespace() || c == '<')
        })
        .filter(|&(at, _)| {
            let header = production[at..].split('{').next().unwrap_or_default();
            let words = header
                .split_whitespace()
                .skip_while(|word| *word != "for")
                .skip(1)
                .take_while(|word| *word != "where");
            // The type is the last word before the clause or the brace; its path ends in its name.
            words.last().is_some_and(|ty| {
                let name = ty.split('<').next().unwrap_or_default();
                name.rsplit("::").next() == Some("OrderStamp")
            })
        })
        .count()
}

/// How many ways besides `OrderClock::stamp` the shipped part of `text` has to make a stamp from
/// nothing: a struct literal through `Self` in an implementation of the stamp, a trait
/// implementation for it, and a derive of `Default` on it.
fn second_constructors(text: &str) -> usize {
    let production = production_part(text);
    let trait_implementations = trait_implementations(&production);
    let literals: usize = production
        .split("impl OrderStamp {")
        .skip(1)
        .map(|part| {
            let body = part.split("\n}\n").next().unwrap_or(part);
            // A literal, and not the return type that a function's brace follows.
            body.match_indices("Self {")
                .filter(|&(at, _)| !body[..at].trim_end().ends_with("->"))
                .count()
        })
        .sum();
    // The attributes that stand just above the type's definition.
    let derives_default = production
        .split("pub struct OrderStamp")
        .next()
        .filter(|before| before.len() < production.len())
        .is_some_and(|before| {
            before
                .lines()
                .rev()
                .take_while(|line| line.trim_start().starts_with("#["))
                .any(|line| line.contains("Default"))
        });
    literals + trait_implementations + usize::from(derives_default)
}

fn sources_under(directory: &Path, found: &mut Vec<(PathBuf, String)>) {
    for entry in std::fs::read_dir(directory).expect("the source directory reads") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            sources_under(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let text = std::fs::read_to_string(&path).expect("a source file reads");
            found.push((path, text));
        }
    }
}

#[test]
fn a_stamp_is_built_only_in_its_own_module_and_the_question_site_takes_one() {
    let mut sources = Vec::new();
    sources_under(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut sources,
    );
    assert!(sources.len() > 100, "the scan reads the crate's sources");

    // The control: the scan counts what it is meant to count, in shipped text and not in a test
    // module.
    let planted = "fn made() { let _ = OrderStamp { boot_epoch, boot_ms }; clock.stamp(); }\n";
    assert_eq!(
        stamp_literals(planted),
        1,
        "a literal in shipped text counts"
    );
    assert_eq!(stamp_calls(planted), 1, "a call in shipped text counts");
    let planted =
        "fn made() {}\n#[cfg(test)]\nmod tests {\n    fn t() { OrderStamp { a }; c.stamp(); }\n}\n";
    assert_eq!(
        stamp_literals(planted),
        0,
        "a literal in a test module does not"
    );
    assert_eq!(stamp_calls(planted), 0, "nor does a call in one");
    // Shipped items may stand after a test module, and the scan reads them.
    let planted = "fn made() {}\n#[cfg(test)]\nmod tests {\n\
        fn t() {\n        c.stamp();\n    }\n}\n\
        fn shipped() { c.stamp(); }\n\
        #[cfg(test)]\nmod more;\nfn last() { c.stamp(); }\n";
    assert_eq!(
        stamp_calls(planted),
        2,
        "a call in a shipped item after a test module counts, whatever stands before it"
    );
    // A second way to make a stamp from nothing is refused.
    for planted in [
        "impl OrderStamp {\n    fn made() -> Self {\n        Self { boot_ms: 0 }\n    }\n}\n",
        "#[derive(Clone, Default)]\npub struct OrderStamp {\n    boot_ms: u64,\n}\n",
        // A trait implementation for the stamp makes one as well.
        "impl From<(BootEpoch, u64)> for OrderStamp {\n    fn from((boot_epoch, boot_ms): \
         (BootEpoch, u64)) -> Self {\n        Self { boot_epoch, boot_ms }\n    }\n}\n",
        "impl Default for OrderStamp {\n    fn default() -> Self {\n        make()\n    }\n}\n",
        // The type may stand behind a path, a reference or a wrapped header.
        "impl Default for super::OrderStamp {\n    fn default() -> Self {\n        make()\n    }\n}\n",
        "impl From<(BootEpoch, u64)> for crate::production::OrderStamp {\n    fn from(_: (BootEpoch, u64)) \
         -> Self {\n        make()\n    }\n}\n",
        "impl<T: Into<u64>> From<T>\n    for OrderStamp\nwhere\n    T: Copy,\n{\n    fn from(_: T) -> Self \
         {\n        make()\n    }\n}\n",
        "impl<'a> From<&'a u64> for &'a OrderStamp {\n    fn from(_: &'a u64) -> Self {\n        make()\n    }\n}\n",
    ] {
        assert_eq!(
            second_constructors(planted),
            1,
            "{planted:?} makes a stamp from nothing"
        );
    }
    // A trait implementation over the stamp for another type, or for another type whose name
    // only begins with the stamp's, makes none.
    for planted in [
        "impl PartialEq<OrderStamp> for u64 {\n    fn eq(&self, _: &OrderStamp) -> bool {\n        true\n    }\n}\n",
        "impl fmt::Debug for OrderStampReader {\n    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {\n        Ok(())\n    }\n}\n",
        "impl Clone for OrderClock {\n    fn clone(&self) -> Self {\n        make()\n    }\n}\n",
        "impl From<OrderStamp> for Wrapper<OrderStamp> {\n    fn from(_: OrderStamp) -> Self {\n        make()\n    }\n}\n",
    ] {
        assert_eq!(
            second_constructors(planted),
            0,
            "{planted:?} makes no stamp"
        );
    }
    assert_eq!(
        second_constructors(
            "impl OrderClock {\n    fn new() -> Self {\n        Self { a }\n    }\n}\n\
             #[derive(Clone, Copy)]\npub struct OrderStamp {\n    boot_ms: u64,\n}\n\
             impl OrderStamp {\n    fn columns(&self) -> u64 {\n        self.boot_ms\n    }\n}\n"
        ),
        0,
        "a literal through `Self` in the clock's implementation is not one"
    );

    let mut callers = Vec::new();
    for (path, text) in &sources {
        let own_module = path.ends_with("src/production.rs");
        if own_module {
            assert_eq!(
                second_constructors(text),
                0,
                "the stamp's module makes a stamp from nothing besides `stamp`"
            );
            assert_eq!(
                stamp_literals(text),
                1,
                "the stamp's module builds one stamp, in `stamp`"
            );
            assert!(
                production_part(text)
                    .split("pub fn stamp")
                    .nth(1)
                    .is_some_and(|body| body.contains("OrderStamp {")),
                "and it is the one in `stamp`"
            );
            continue;
        }
        assert_eq!(
            stamp_literals(text),
            0,
            "{} builds a stamp with a struct literal; only the stamp's own module does",
            path.display()
        );
        // The test helper stamps a clock of its own, which is not a site.
        if !path.ends_with("src/testing.rs") {
            for _ in 0..stamp_calls(text) {
                callers.push(path.clone());
            }
        }
    }
    assert_eq!(
        callers.len(),
        1,
        "the shipped code takes a stamp at one site; it takes it at {callers:?}"
    );
    assert!(
        callers[0].ends_with("src/service.rs"),
        "and that is the service"
    );
    let service = sources
        .iter()
        .find(|(path, _)| path.ends_with("src/service.rs"))
        .map(|(_, text)| production_part(text))
        .expect("the service's source");
    let reading = service
        .split("fn question_reading")
        .nth(1)
        .and_then(|rest| rest.split("\n    }\n").next())
        .expect("the question's reading is in the service");
    assert_eq!(
        reading.matches(".stamp()").count(),
        1,
        "the site is the question's reading"
    );
}

// What the ledger keeps of a stamp.

#[test]
fn a_created_question_keeps_its_stamp_through_a_replay_and_a_closed_read() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let journal = Journal::open(&path).expect("the journal opens");
    let questions =
        Questions::open(Some(path.as_path()), session(), SessionEpoch::V1).expect("the ledger");
    let (created, _) = questions
        .create(
            &source(),
            &ask("push-anyway"),
            now(1_000),
            order_stamp(7_000),
        )
        .expect("the agent asks");
    assert_eq!(
        held(&journal, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 7_000)),
        "the creation's row holds the epoch and the reading of its stamp"
    );

    let replayed = questions.events_since(0, 100).expect("the feed replays");
    assert_eq!(replayed.len(), 1, "the feed holds the creation");
    assert_eq!(
        held(&journal, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 7_000)),
        "a replay of the feed leaves the stamp as it was"
    );

    questions
        .cancel(
            &QuestionCancelParams {
                session_id: session(),
                question_id: created.question.question_id,
                expected_revision: created.question.revision,
            },
            now(2_000),
        )
        .expect("the question is cancelled");
    assert_eq!(
        held(&journal, 2),
        None,
        "the row of another kind of the same question holds no stamp"
    );

    // An answered question and an expired one: their creation rows hold their stamps, and the
    // rows of their resolutions hold SQL NULL in both cells, read from the file itself, since the
    // reader's `None` also means cells that are malformed or half filled.
    let (answered, _) = questions
        .create(&source(), &ask("answer-me"), now(3_000), order_stamp(8_000))
        .expect("the agent asks again");
    questions
        .answer(
            &ActorId::new("local:501").expect("a principal"),
            None,
            &QuestionAnswerParams {
                session_id: session(),
                question_id: answered.question.question_id,
                expected_revision: answered.question.revision,
                answer: QuestionAnswer::Decision { decided: true },
            },
            now(4_000),
        )
        .expect("the person answers");
    let mut short = ask("let-me-expire");
    short.requested_expiry_ms = Nullable::some(DurationMs::new(60_000));
    questions
        .create(&source(), &short, now(5_000), order_stamp(8_500))
        .expect("the agent asks a third time");
    let swept = questions.sweep(now(5_000 + 60_001)).expect("sweeps");
    assert_eq!(
        swept.len(),
        1,
        "the question that was asked to expire expires"
    );
    for (sequence, stamped) in [
        (1, Some(7_000)),
        (2, None),
        (3, Some(8_000)),
        (4, None),
        (5, Some(8_500)),
        (6, None),
    ] {
        assert_eq!(
            null_cells(&path, sequence),
            (stamped.is_none(), stamped.is_none()),
            "the row at sequence {sequence} holds both cells or neither"
        );
        assert_eq!(
            held(&journal, sequence),
            stamped.map(|reading| (ORDER_STAMP_BOOT_EPOCH, reading)),
            "and the row at sequence {sequence} reads as its stamp, or as none"
        );
    }

    drop(questions);
    drop(journal);
    let reopened = Journal::open_existing(&path).expect("the closed journal opens again");
    assert_eq!(
        held(&reopened, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 7_000)),
        "a read of the closed journal keeps the stamp"
    );
    assert_eq!(
        held(&reopened, 2),
        None,
        "and the other row still holds none"
    );
}

// Each reader reads its own row.

fn a_notification() -> kr_term::sideeffect::SideEffect {
    kr_term::sideeffect::SideEffect {
        kind: kr_term::sideeffect::SideEffectKind::Notification {
            title: None,
            body: "the build finished".to_owned(),
            id: None,
            urgency: kr_term::sideeffect::NotificationUrgency::Normal,
            display: kr_term::sideeffect::NotificationDisplay::Always,
        },
        destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
        at: 0,
    }
}

/// A journal in `directory` that holds one host event and one question, each with sequence 1, the
/// question stamped at `reading_ms`.
fn session_holding_one_of_each(directory: &Path, reading_ms: u64) -> Journal {
    let path = directory.join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    journal
        .record_host_events([&a_notification()], TimestampMs::new(1_000))
        .expect("the host event is recorded");
    let questions =
        Questions::open(Some(path.as_path()), session(), SessionEpoch::V1).expect("the ledger");
    questions
        .create(
            &source(),
            &ask("push-anyway"),
            now(1_000),
            order_stamp(reading_ms),
        )
        .expect("the agent asks");
    journal
}

#[test]
fn a_question_and_a_host_event_with_one_sequence_are_each_read_by_their_own_row() {
    let first = tempfile::tempdir().expect("a directory on the internal disk");
    let second = tempfile::tempdir().expect("a second directory");
    let journal = session_holding_one_of_each(first.path(), 5_000);
    let other = session_holding_one_of_each(second.path(), 6_000);

    assert!(
        journal.host_event(1).expect("reads").is_some(),
        "the host event with sequence 1 is there"
    );
    assert_eq!(
        journal.host_event_evidence(1).expect("reads"),
        None,
        "the host event is not stamped in this part, and the question's stamp is not its"
    );
    assert_eq!(
        held(&journal, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 5_000)),
        "the question with the same sequence is read by its own row"
    );
    assert_eq!(
        held(&other, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 6_000)),
        "the second session's sequence 1 is read from its own journal"
    );
}

// The stamp is in the row the commit made.

#[test]
fn a_committed_creation_row_holds_both_columns_when_the_writer_stops_after_the_commit() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    drop(Journal::open(&path).expect("the journal opens"));
    let questions = Arc::new(
        Questions::open(Some(path.as_path()), session(), SessionEpoch::V1).expect("the ledger"),
    );
    let (arrived, let_go) = questions.stall_after_commit();
    let writer = {
        let questions = Arc::clone(&questions);
        std::thread::spawn(move || {
            questions.create(
                &source(),
                &ask("push-anyway"),
                now(1_000),
                order_stamp(9_000),
            )
        })
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(async { tokio::time::timeout(Duration::from_secs(60), arrived).await })
        .expect("the writer reached the point after its commit")
        .expect("the writer reports its arrival");

    // What a worker that ended here leaves: the committed file, read by a store opened anew.
    let reopened = Journal::open_existing(&path).expect("the journal opens anew");
    let row = held(&reopened, 1);
    drop(let_go);
    writer
        .join()
        .expect("the writer ends")
        .expect("the question is created");
    assert_eq!(
        row,
        Some((ORDER_STAMP_BOOT_EPOCH, 9_000)),
        "the row the commit made holds both columns"
    );
}

// The question's reading, through the create arm that ships.
//
// The arm binds its caller to the session before it runs, and a caller outside the session is
// refused before any clock is read. So the session's own shell runs this program's application
// half, which asks the question as a process inside the session does.

const HALF: &str = "ask_a_question_from_inside_the_session";
const ENDPOINT: &str = "KR_EVIDENCE_ENDPOINT";
const ENVIRONMENT: &str = "KR_EVIDENCE_ENVIRONMENT";
const SESSION: &str = "KR_EVIDENCE_SESSION";
const FOLDER: &str = "KR_EVIDENCE_FOLDER";
const JOURNAL: &str = "KR_EVIDENCE_JOURNAL";

/// The application half of the cases that ask a question from inside a session. It does nothing,
/// and passes, unless the session of one of those cases started it.
#[test]
#[ignore = "the application half of the cases \
            a_question_s_stamp_is_read_before_the_ledger_holds_it_and_before_any_other_clock_read \
            and a_question_s_stamp_is_read_from_the_order_counter_before_the_continuous_clock, \
            which start it in their own session"]
fn ask_a_question_from_inside_the_session() {
    let (Some(endpoint), Ok(environment_id), Ok(session_id), Some(folder), Some(journal)) = (
        std::env::var_os(ENDPOINT),
        std::env::var(ENVIRONMENT),
        std::env::var(SESSION),
        std::env::var_os(FOLDER),
        std::env::var_os(JOURNAL),
    ) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let journal = PathBuf::from(journal);
    let environment_id: EnvironmentId = environment_id.parse().expect("an environment");
    let session_id: SessionId = session_id.parse().expect("a session");
    std::fs::write(folder.join("asking"), b"").expect("the half says it has begun");
    let (outcome, feed) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async move {
            let asked = async {
                let endpoint = kr_ipc::paths::Endpoint::from_path(PathBuf::from(endpoint))
                    .expect("the worker's endpoint");
                // The session's shell starts this half before the worker listens.
                let mut worker = loop {
                    match LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await {
                        Ok(worker) => break worker,
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    }
                };
                // The question, and then the same question again: an exact retry, which the ledger
                // answers with the question it holds and writes no row for.
                let mut outcomes = Vec::new();
                for _ in 0..2 {
                    outcomes.push(
                        worker
                            .mutate(
                                Method::QuestionCreate,
                                ActionId::new(kr_ipc::new_uuid()),
                                ActionTarget {
                                    environment_id,
                                    session_id: Nullable::some(session_id),
                                    session_epoch: Nullable::some(SessionEpoch::V1),
                                    application_instance_id: Nullable::null(),
                                    agent_binding_revision: Nullable::null(),
                                },
                                &ask_in(session_id),
                            )
                            .await
                            .map_or_else(
                                |error| format!("failed: {error:?}"),
                                |answer| {
                                    answer.map_or_else(
                                        |error| format!("refused: {error:?}"),
                                        |_| "created".to_owned(),
                                    )
                                },
                            ),
                    );
                }
                // The feed is counted here, while this process lives: the ledger expires a question
                // only once the process that asked it has ended, so every row beyond the creation
                // row that this count finds was written by a request.
                let feed = feed_rows(&journal)
                    .map_or_else(|error| format!("failed: {error}"), |rows| rows.to_string());
                (outcomes.join("; retry: "), feed)
            };
            tokio::time::timeout(Duration::from_secs(60), asked)
                .await
                .unwrap_or_else(|_| {
                    (
                        "the half's own limit passed".to_owned(),
                        "not counted".to_owned(),
                    )
                })
        });
    std::fs::write(folder.join("feed"), feed).expect("the half says what the feed held");
    std::fs::write(folder.join("outcome"), outcome).expect("the half says how it ended");
}

/// The rows of the question feed, read through a connection that writes nothing.
fn feed_rows(journal: &Path) -> Result<u64, String> {
    let connection =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    connection
        .query_row("SELECT COUNT(*) FROM question_events", [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|count| u64::try_from(count).unwrap_or(0))
        .map_err(|error| error.to_string())
}

fn ask_in(session_id: SessionId) -> QuestionCreateParams {
    QuestionCreateParams {
        session_id,
        ..ask("push-anyway")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Counter {
    Order,
    Boot,
}

/// One read of the shared clock: which counter, on which thread and in which task (a read made
/// outside every task has none), whether the application half had begun, what the ledger held at
/// that moment, and what the read returned.
///
/// A thread does not identify a request: the runtime lends one thread to a task after another, so
/// a read that another task made on a thread can stand just before a request's own reads on it.
#[derive(Clone, Debug)]
struct Read {
    counter: Counter,
    thread: std::thread::ThreadId,
    task: Option<tokio::task::Id>,
    half_begun: bool,
    rows: Result<u64, String>,
    reading: u64,
}

/// The host's own clocks, recording each read with the number of rows the question ledger held
/// when it was made.
#[derive(Debug)]
struct Recording {
    journal: PathBuf,
    half_begun: PathBuf,
    reads: Mutex<Vec<Read>>,
}

impl Recording {
    fn new(journal: PathBuf, half_begun: PathBuf) -> Self {
        Self {
            journal,
            half_begun,
            reads: Mutex::new(Vec::new()),
        }
    }

    /// The rows the question ledger holds, read through a connection of its own.
    fn rows_held(&self) -> Result<u64, String> {
        let Ok(connection) = rusqlite::Connection::open_with_flags(
            &self.journal,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) else {
            return Ok(0);
        };
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let mut rows = 0_u64;
        for table in ["questions", "question_events"] {
            match connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(count) => rows += u64::try_from(count).unwrap_or(0),
                Err(rusqlite::Error::SqliteFailure(_, Some(why)))
                    if why.starts_with("no such table") => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(rows)
    }

    fn note(&self, counter: Counter, reading: u64) -> u64 {
        // The ledger is counted only once the half has begun: no case reads an earlier read's rows.
        let half_begun = self.half_begun.exists();
        let read = Read {
            counter,
            thread: std::thread::current().id(),
            task: tokio::task::try_id(),
            half_begun,
            rows: if half_begun { self.rows_held() } else { Ok(0) },
            reading,
        };
        self.reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(read);
        reading
    }

    fn reads(&self) -> Vec<Read> {
        self.reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SharedClock for Recording {
    fn boot_elapsed_ms(&self) -> u64 {
        self.note(Counter::Boot, kr_ipc::clock::boot_elapsed_ms())
    }

    fn order_elapsed_ms(&self) -> u64 {
        self.note(Counter::Order, kr_ipc::clock::order_elapsed_ms())
    }
}

/// What a session's own application asked, and what the host's clocks were asked meanwhile.
struct Asked {
    /// Whether the application half began inside the session.
    half_began: bool,
    /// What the half wrote when it ended: `created` when the worker made its question.
    outcome: String,
    /// The rows of the question feed that the half counted itself as soon as its retry was
    /// answered, while its own process lived.
    feed_at_retry: String,
    reads: Vec<Read>,
    journal: PathBuf,
    boot_epoch: u64,
    /// The temporary host whose folders hold the journal: it stays until the case ends, so that
    /// the case can open the journal after the session.
    _host: kr_ipc::testing::TempHost,
}

/// Runs a session whose shell runs the application half, which asks one question over the
/// worker's endpoint, ends the session, and returns what its clocks were asked.
async fn question_asked_from_inside_a_session() -> Asked {
    let folder = tempfile::tempdir().expect("a directory for the half's marks");
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let boot_epoch = kr_ipc::identity::boot_epoch(&boot)
        .expect("a boot epoch")
        .get();
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = Arc::new(
        ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );
    let journal_path = environment.journal_database(session_id);
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let program = std::env::current_exe().expect("this program's path");
    let script = format!(
        "{ENDPOINT}={} {ENVIRONMENT}={} {SESSION}={} {FOLDER}={} {JOURNAL}={} {} --exact {HALF} \
         --include-ignored --nocapture --test-threads 1; while true; do sleep 1; done",
        kr_worker::testing::shell_quoted(endpoint.as_path()),
        kr_worker::testing::shell_word(&environment_id.to_string()),
        kr_worker::testing::shell_word(&session_id.to_string()),
        kr_worker::testing::shell_quoted(folder.path()),
        kr_worker::testing::shell_quoted(&journal_path),
        kr_worker::testing::shell_quoted(&program),
    );
    let recording = Arc::new(Recording::new(
        journal_path.clone(),
        folder.path().join("asking"),
    ));
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script(&script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal_path.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    };
    let mut session = Session::open(config).expect("opens the session");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    session.launch().expect("launches the shell");
    let clock: Arc<dyn SharedClock> = Arc::clone(&recording) as Arc<dyn SharedClock>;
    let runtime = Arc::new(SessionRuntime::start(session, clock).expect("starts the runtime"));
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot,
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                journal_path: Some(journal_path.clone()),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    let closing = kr_worker::testing::ClosedOnDrop::of(&runtime);

    let outcome = folder.path().join("outcome");
    let started = Instant::now();
    while !outcome.exists() && started.elapsed() < Duration::from_secs(90) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let half_began = folder.path().join("asking").exists();
    let outcome = std::fs::read_to_string(&outcome).unwrap_or_default();
    // The half writes the count before its outcome, so the count is there once the outcome is.
    let feed_at_retry = std::fs::read_to_string(folder.path().join("feed")).unwrap_or_default();

    // The clocks' log is read after the session has ended.
    drop(closing);
    drop(serving);
    drop(service);
    drop(runtime);
    Asked {
        half_began,
        outcome,
        feed_at_retry,
        reads: recording.reads(),
        journal: journal_path,
        boot_epoch,
        _host: temp,
    }
}

/// One request of the application half as the worker's clocks saw it: the read of the order
/// counter, and the clock reads that stood next to it in the task that made it.
#[derive(Debug)]
struct Request {
    order: Read,
    /// The counter read just before it in that task since the half began, if any.
    before: Option<Counter>,
    /// The counter read just after it in that task, if any.
    after: Option<Counter>,
}

/// The requests that the worker's clocks saw after the application half began, one for each read
/// of the order counter, in the order the reads were made.
///
/// The worker serves a request inside the task of its connection, so the reads that belong to a
/// request are those of that task. Reads of other tasks, and of the ledger's own reader thread,
/// which has no task, stand between them whatever thread they were made on.
fn the_requests(reads: &[Read]) -> Vec<Request> {
    let began: Vec<&Read> = reads.iter().filter(|read| read.half_begun).collect();
    began
        .iter()
        .enumerate()
        .filter(|(_, read)| read.counter == Counter::Order)
        .map(|(at, order)| {
            assert!(
                order.task.is_some(),
                "the worker reads the order counter inside the task of the connection it serves, \
                 but the read on thread {:?} was made outside every task",
                order.thread
            );
            let in_the_task: Vec<&&Read> = began[..=at]
                .iter()
                .filter(|read| read.task == order.task)
                .collect();
            Request {
                order: (**order).clone(),
                before: in_the_task
                    .len()
                    .checked_sub(2)
                    .map(|before| in_the_task[before].counter),
                after: began[at + 1..]
                    .iter()
                    .find(|read| read.task == order.task)
                    .map(|read| read.counter),
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_s_stamp_is_read_before_the_ledger_holds_it_and_before_any_other_clock_read() {
    let asked = question_asked_from_inside_a_session().await;
    assert!(
        asked.half_began,
        "the application half never began inside the session"
    );
    assert_eq!(
        asked.outcome, "created; retry: created",
        "the application inside the session asked its question, the worker created it, and the \
         exact retry was answered"
    );
    // The half counted the feed itself as soon as its retry was answered, while its own process
    // lived. The ledger expires a question only once the process that asked it has ended, so any
    // row beyond the creation row at that moment is a row of one of the two requests, whatever its
    // kind: the exact retry wrote none.
    assert_eq!(
        asked.feed_at_retry, "1",
        "the exact retry wrote no row of its own, but the feed the half counted while it lived \
         held {:?} rows instead of the creation row alone",
        asked.feed_at_retry
    );
    // Two requests reach the arm, the question and its exact retry, and the worker reads the order
    // counter once for each: a second stamp for one request is a second read.
    let requests = the_requests(&asked.reads);
    assert_eq!(
        requests.len(),
        2,
        "the worker reads the order counter once for each of the question's two requests, but \
         its reads were {:?}",
        asked.reads
    );
    let first = &requests[0];
    assert_eq!(
        first.before, None,
        "the first clock read of the question's request is the order counter's, but the worker \
         read {:?} first",
        first.before
    );
    assert_eq!(
        first.order.rows,
        Ok(0),
        "the ledger holds nothing of the question when the stamp is read"
    );

    // The stamp that was read is the one the ledger kept.
    let journal =
        Journal::open_existing(&asked.journal).expect("the journal opens after the session");
    assert_eq!(
        held(&journal, 1),
        Some((asked.boot_epoch, first.order.reading)),
        "the question's creation row holds the reading the worker took"
    );
    // The ledger's own reader expires a question once the process that asked it has ended, and the
    // half ends as soon as its retry is answered, so that expiry can land before the session closes
    // or after it. After the creation row the feed may therefore hold this question's own expiry at
    // sequence 2, and nothing else. This check accepts that one row from any writer: the half's
    // count above, taken while its process lived, is what shows the retry wrote no row of its own.
    let created = journal
        .question_event(1)
        .expect("the journal reads the feed")
        .expect("the feed holds the question's creation row");
    let after_creation: Vec<_> = journal
        .question_events_after(1, 16)
        .expect("the journal reads the feed")
        .into_iter()
        .map(|(sequence, event)| (sequence, event.kind, event.question.question_id))
        .collect();
    assert!(
        after_creation.is_empty()
            || after_creation == [(2, QuestionEventKind::Expired, created.question.question_id)],
        "after the creation row the feed holds at most the question's own expiry, but it holds \
         {after_creation:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_s_stamp_is_read_from_the_order_counter_before_the_continuous_clock() {
    let asked = question_asked_from_inside_a_session().await;
    assert!(
        asked.half_began,
        "the application half never began inside the session"
    );
    assert_eq!(
        asked.outcome, "created; retry: created",
        "the application inside the session asked its question, the worker created it, and the \
         exact retry was answered"
    );
    let requests = the_requests(&asked.reads);
    assert_eq!(
        requests.len(),
        2,
        "the worker reads the order counter once for each of the question's two requests, but \
         its reads were {:?}",
        asked.reads
    );
    for (number, request) in requests.iter().enumerate() {
        assert_eq!(
            request.after,
            Some(Counter::Boot),
            "request {number}: the continuous clock is read right after the order counter, but \
             the next read in its task was {:?}",
            request.after
        );
    }
    assert_ne!(
        requests[0].before,
        Some(Counter::Boot),
        "the order counter is read before the continuous clock, but the continuous clock was \
         read first"
    );
}

/// The runtime lends one thread to a task after another, so another task's read of the continuous
/// clock can stand on a request's thread just before the request's own reads. The request is told
/// by its task: that read is not its own, and a read of its own before the order counter's is.
#[tokio::test]
async fn a_request_is_told_from_the_clock_reads_other_tasks_make_on_its_thread() {
    let other = tokio::spawn(async { tokio::task::id() })
        .await
        .expect("a task");
    let request = tokio::spawn(async { tokio::task::id() })
        .await
        .expect("a task");
    let thread = std::thread::current().id();
    let read = |counter: Counter, task: tokio::task::Id| Read {
        counter,
        thread,
        task: Some(task),
        half_begun: true,
        rows: Ok(0),
        reading: 0,
    };
    let requests = the_requests(&[
        read(Counter::Boot, other),
        read(Counter::Order, request),
        read(Counter::Boot, request),
    ]);
    assert_eq!(
        requests.len(),
        1,
        "one read of the order counter, one request"
    );
    assert_eq!(
        requests[0].before, None,
        "a read that another task made on the request's thread is not a read of the request"
    );
    assert_eq!(
        requests[0].after,
        Some(Counter::Boot),
        "the continuous clock read right after the order counter in the request's task is the \
         request's"
    );
    let premature = the_requests(&[read(Counter::Boot, request), read(Counter::Order, request)]);
    assert_eq!(
        premature[0].before,
        Some(Counter::Boot),
        "a read of the continuous clock in the request's own task before the order counter's is a \
         read of the request"
    );
}
