//! The order stamp a record is made with: where it is read, when it is read, and what the journal
//! and the ledger keep of it.
//!
//! A question's record, a package's revocation and its clearance, a turn that ended and a command
//! that failed carry a reading of the host's order counter that the worker takes before it makes
//! the record. These cases show that the reading is taken once at each site, by one function,
//! before the record's words exist and before anything holds the record; that a question's is read
//! from the order counter before the continuous clock; and that the ledger and the journal write
//! it into the same row as the record, and into no other row.

#[cfg(unix)]
#[path = "common/shutdown.rs"]
mod shutdown;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kr_ipc::client::LocalClient;
use kr_ipc::clock::SharedClock;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::admission::{
    AdmissionRevocation, AdmittedPackage, FrameId, ReleaseState, RevocationPolicy,
};
use kr_protocol::attention::{AdapterTransition, SessionEventNotice};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActorId, AgentTurnId, ApplicationInstanceId, BrokerBindingId, BuildId, ConnectionId,
    ControllerGeneration, EnvironmentId, SessionEpoch, SessionId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::question::{
    QuestionAnswer, QuestionAnswerParams, QuestionCancelParams, QuestionCreateParams,
    QuestionEventKind, QuestionKind,
};
use kr_protocol::scalars::{Digest256, DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::broker::Broker;
use kr_worker::broker::binder::{AdapterNotice, MatchedExecutable};
use kr_worker::broker::catalogue::Admissions;
use kr_worker::broker::catalogue::testing::{self as catalogue, Snapshot};
use kr_worker::broker::connectors::{ConnectorSources, fixture};
use kr_worker::journal::Journal;
use kr_worker::notices::SessionNotices;
use kr_worker::persistence::JournalHealth;
use kr_worker::questions::{Now, Questions, VerifiedSource};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use kr_worker::testing::{ORDER_STAMP_BOOT_EPOCH, WatchedClock, order_clock, order_stamp};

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

/// Whether the two evidence cells of one row of `table` are SQL NULL, read from the file through
/// a connection that writes nothing.
fn null_cells(path: &Path, table: &str, sequence: u64) -> (bool, bool) {
    let connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("the journal's file opens");
    connection
        .query_row(
            &format!(
                "SELECT produced_boot_epoch IS NULL, produced_boot_ms IS NULL
                 FROM {table} WHERE sequence = ?1"
            ),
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

#[allow(
    dead_code,
    reason = "only the source lexer and function boundaries are needed here"
)]
#[path = "standing_scan/mod.rs"]
mod scan;

fn code_of(text: &str) -> String {
    scan::blank(text).split_whitespace().collect::<String>()
}

/// Where in `text` the first reading of the stamp is: a call `.stamp()`, or a path to the function,
/// `OrderClock::stamp`, as `map` takes it.
fn first_stamp(text: &str) -> Option<usize> {
    [text.find(".stamp()"), text.find("OrderClock::stamp")]
        .into_iter()
        .flatten()
        .min()
}

/// How many times the shipped part of `text` takes a stamp, by a call or by a path to the function.
fn stamp_calls(text: &str) -> usize {
    let code = code_of(&production_part(text));
    code.matches(".stamp()").count() + code.matches("OrderClock::stamp").count()
}

/// The text of the function `name` in shipped text: from its head to the closing brace that the
/// formatter puts on a line of its own at the indentation of the `fn`.
fn function_body(production: &str, name: &str) -> String {
    let head = format!("fn {name}(");
    let at = production
        .find(&head)
        .unwrap_or_else(|| panic!("the shipped text has `{head}`"));
    let line = production[..at].rfind('\n').map_or(0, |end| end + 1);
    let indent = production[line..at]
        .chars()
        .take_while(|c| *c == ' ')
        .count();
    let close = format!("\n{}}}\n", " ".repeat(indent));
    let rest = &production[at..];
    rest.split(&close).next().unwrap_or(rest).to_owned()
}

/// Whether the body reads the stamp before it reaches `later`, which it holds.
fn stamp_precedes(body: &str, later: &str) -> bool {
    let code = code_of(body);
    match (first_stamp(&code), code.find(&code_of(later))) {
        (Some(stamp), Some(at)) => stamp < at,
        _ => false,
    }
}

/// The headers of the implementations in `production`, each with the place its `impl` stands at:
/// the text from the keyword to the brace that opens the body.
fn impl_headers(production: &str) -> Vec<(usize, &str)> {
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
        .map(|(at, _)| (at, production[at..].split('{').next().unwrap_or_default()))
        .collect()
}

/// Whether `ty`, the last word of a header before its clause, names the stamp: its path ends in
/// the stamp's name, whatever stands in front of it.
fn names_the_stamp(ty: &str) -> bool {
    let name = ty.split('<').next().unwrap_or_default();
    name.rsplit("::").next() == Some("OrderStamp")
}

/// How many trait implementations for the stamp the shipped text holds: each header
/// `impl .. for <path>OrderStamp`, wherever it wraps, counted by the last segment of the type's
/// path.
fn trait_implementations(production: &str) -> usize {
    impl_headers(production)
        .into_iter()
        .filter(|(_, header)| {
            let words = header
                .split_whitespace()
                .skip_while(|word| *word != "for")
                .skip(1)
                .take_while(|word| *word != "where");
            // The type is the last word before the clause or the brace; its path ends in its name.
            words.last().is_some_and(names_the_stamp)
        })
        .count()
}

/// How many struct literals through `Self` the shipped text holds in an inherent implementation of
/// the stamp: each header `impl <path>OrderStamp`, with no `for`, counted by the last segment of the
/// type's path, as the trait implementations are.
fn inherent_literals(production: &str) -> usize {
    impl_headers(production)
        .into_iter()
        .filter(|(_, header)| {
            let mut words = header.split_whitespace().peekable();
            let is_trait = header.split_whitespace().any(|word| word == "for");
            let ty = words.by_ref().take_while(|word| *word != "where").last();
            !is_trait && ty.is_some_and(names_the_stamp)
        })
        .map(|(at, header)| {
            let part = &production[at + header.len()..];
            let body = part.split("\n}\n").next().unwrap_or(part);
            // A literal, and not the return type that a function's brace follows.
            body.match_indices("Self {")
                .filter(|&(at, _)| !body[..at].trim_end().ends_with("->"))
                .count()
        })
        .sum()
}

/// How many ways besides `OrderClock::stamp` the shipped part of `text` has to make a stamp from
/// nothing: a struct literal through `Self` in an implementation of the stamp, however the type's
/// path is spelled, a trait implementation for it, and a derive of `Default` or of `Deserialize`
/// on it.
///
/// What it does not see: a type alias of the stamp, a derive that wraps over several lines or that
/// stands behind `cfg_attr`, a derive of any other trait that builds a value from nothing, a macro
/// that expands to a constructor, and an implementation in a module that `production` holds, whose
/// text is not this file's.
fn second_constructors(text: &str) -> usize {
    let production = production_part(text);
    let literals = inherent_literals(&production);
    let trait_implementations = trait_implementations(&production);
    // The attributes that stand just above the type's definition.
    let derives_from_nothing = production
        .split("pub struct OrderStamp")
        .next()
        .filter(|before| before.len() < production.len())
        .is_some_and(|before| {
            before
                .lines()
                .rev()
                .take_while(|line| line.trim_start().starts_with("#["))
                .any(|line| line.contains("Default") || line.contains("Deserialize"))
        });
    literals + trait_implementations + usize::from(derives_from_nothing)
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

fn stream_order(stream: &str, duplex: &str) -> bool {
    fn body(source: &str, name: &str) -> String {
        let code: Vec<_> = scan::without_test_modules(&scan::blank(source))
            .chars()
            .collect();
        code.iter()
            .zip(scan::function_at(&code))
            .filter_map(|(c, owner)| {
                (owner.as_deref() == Some(name) && !c.is_whitespace()).then_some(*c)
            })
            .collect::<String>()
            .replace(",)", ")")
            .replace(",}", "}")
    }
    let entry = body(stream, "read_upstream_frame");
    let relay = body(duplex, "carry_upstream");
    let marked = body(stream, "read_marked_upstream_frame");
    let stamp = "letstamp=clock.as_ref().map(crate::production::OrderClock::stamp);";
    let history = "instance.note_turn(HistoryKind::TurnEnded,&turn,now,privacy);";
    let notice = "notices.push(kr_protocol::attention::SessionEventNotice::TurnCompleted{turn_id:turn.clone()},stamp);";
    entry == "{self.read_marked_upstream_frame(connection,method,frame,now,self.observation.privacy_mark());"
        && relay.contains("}self.broker.read_marked_upstream_frame(self.connection,&forwarded.method,frame,now,privacy);")
        && relay.matches("read_marked_upstream_frame(").count() == 1
        && !relay.contains("read_upstream_frame")
        && !relay.contains("privacy_mark(")
        && !marked.contains("privacy_mark(")
        && ["OrderClock::stamp", "TurnEnded", "TurnCompleted"]
            .iter().all(|part| marked.matches(*part).count() == 1)
        && marked.contains(&format!("{{{stamp}{history}"))
        && marked.split_once(history).is_some_and(|(_, rest)| rest.contains(&format!("{{{notice}")))
}

#[test]
fn the_stream_routes_both_reads_to_the_stamp_before_history_and_notice() {
    assert!(stream_order(
        include_str!("../src/broker/stream.rs"),
        include_str!("../src/broker/duplex.rs")
    ));
    let entry = "fn read_upstream_frame() { self.read_marked_upstream_frame(
        connection, method, frame, now, self.observation.privacy_mark(), ); }";
    let relay = "fn carry_upstream() { if ready {} self.broker.read_marked_upstream_frame(
        self.connection, &forwarded.method, frame, now, privacy); }";
    let stamp = "let stamp = clock.as_ref().map(crate::production::OrderClock::stamp);";
    let history = "instance.note_turn(HistoryKind::TurnEnded, &turn, now, privacy);";
    let notice = "notices.push(kr_protocol::attention::SessionEventNotice::TurnCompleted {
        turn_id: turn.clone(), }, stamp, );";
    let sample = format!(
        "{entry} fn read_marked_upstream_frame() {{ {stamp} {history} if ready {{ {notice} }} }}"
    );
    assert!(stream_order(&sample, relay));
    assert!(!stream_order(
        &sample.replace("self.read_", "other.read_"),
        relay
    ));
    assert!(!stream_order(
        &sample,
        &relay.replace("self.broker.", "other.broker.")
    ));
    let twice = relay.replace(
        "if ready",
        "self.broker.read_marked_upstream_frame(other); if ready",
    );
    assert!(!stream_order(&sample, &twice));
    let unmarked = relay.replace(
        "if ready",
        "self.broker.read_upstream_frame(other); if ready",
    );
    assert!(!stream_order(&sample, &unmarked));
    let reread = relay.replace("if ready", "let privacy = self.privacy_mark(); if ready");
    assert!(!stream_order(&sample, &reread));
    for broken in [
        format!(
            "{entry} fn read_marked_upstream_frame() {{ if ready {{ {notice} }} if ended {{ {stamp} {history} }} }}"
        ),
        sample.replace("if ready", "let privacy = self.privacy_mark(); if ready"),
        sample
            .replace(stamp, "")
            .replace(history, &format!("{history} {stamp}")),
        sample.replace(stamp, &format!("{stamp} {stamp}")),
        sample.replace(
            stamp,
            &format!("instance.note_turn(\nHistoryKind::TurnEnded, &turn, now, privacy,); {stamp}"),
        ),
        sample.replace("if ready", &format!("{history} if ready")),
        sample.replace(
            "if ready",
            "instance.note_turn(TurnEnded, &turn, now, privacy); if ready",
        ),
        sample.replace(
            notice,
            &format!("{notice} notices.push(TurnCompleted {{ turn_id }}, stamp);"),
        ),
        sample.replace(notice, &format!("{notice} {notice}")),
        sample.replace(notice, &format!("/* {notice} */")),
        sample.replace(notice, &format!("let decoy = r#\"{notice}\"#;")),
        sample.replace("notices.push(", "other.push("),
    ] {
        assert!(!stream_order(&broken, relay));
    }
}

#[test]
fn a_stamp_is_built_only_in_its_own_module_and_six_sites_take_one() {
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
        // An inherent implementation that spells the type with a path makes one as well.
        "impl crate::production::OrderStamp {\n    fn forged() -> Self {\n        Self { boot_ms: 0 }\n    }\n}\n",
        "impl self::OrderStamp {\n    fn forged() -> Self {\n        Self { boot_ms: 0 }\n    }\n}\n",
        "impl super::OrderStamp {\n    fn forged() -> Self {\n        Self { boot_ms: 0 }\n    }\n}\n",
        "impl<'a> OrderStamp {\n    fn forged() -> Self {\n        Self { boot_ms: 0 }\n    }\n}\n",
        // A derive that builds a value from nothing besides `Default`.
        "#[derive(Clone, Deserialize)]\npub struct OrderStamp {\n    boot_ms: u64,\n}\n",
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
        // An inherent implementation of another type whose name only begins with the stamp's.
        "impl crate::production::OrderStampReader {\n    fn made() -> Self {\n        Self { a }\n    }\n}\n",
        "#[derive(Clone, Copy)]\npub struct OrderStampReader {\n    boot_ms: u64,\n}\n",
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

    // The source order that the two binder sites are held to: the stamp comes before the words.
    assert!(
        stamp_precedes(
            "fn f() { let s = c.stamp(); let r = format!(\"x\"); }",
            "format!("
        ),
        "the control: a stamp before the words is in order"
    );
    assert!(
        stamp_precedes(
            "fn f() { let s = c.map(OrderClock::stamp); X { r: format!(\"x\") } }",
            "X {"
        ),
        "a path to the function counts as the stamp"
    );
    assert!(
        !stamp_precedes(
            "fn f() { let r = format!(\"x\"); let s = c.stamp(); }",
            "format!("
        ),
        "a stamp after the words is out of order"
    );
    assert!(
        !stamp_precedes(
            "fn f() { let r = format!(\"x\");\n // c.stamp()\n }",
            "format!("
        ),
        "a comment is no stamp"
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
    // The six sites, each in its own function and each once: a question's creation, a package's
    // revocation and its clearance, a turn that ended on the bridge and on the stream, and a
    // command that failed.
    let sites = [
        ("src/service.rs", "question_reading"),
        ("src/broker/binder.rs", "apply_revocation"),
        ("src/broker/binder.rs", "revoked_settled"),
        ("src/broker/bridge.rs", "observe_bridge"),
        ("src/broker/stream.rs", "read_marked_upstream_frame"),
        ("src/session.rs", "command_failed"),
    ];
    assert_eq!(
        callers.len(),
        sites.len(),
        "the shipped code takes a stamp at six sites; it takes it at {callers:?}"
    );
    for (file, function) in sites {
        let text = sources
            .iter()
            .find(|(path, _)| path.ends_with(file))
            .map(|(_, text)| production_part(text))
            .unwrap_or_else(|| panic!("the source of {file}"));
        assert_eq!(
            stamp_calls(&function_body(&text, function)),
            1,
            "`{function}` in {file} takes the stamp once"
        );
        let in_file = callers.iter().filter(|path| path.ends_with(file)).count();
        assert_eq!(
            in_file,
            sites.iter().filter(|(site, _)| *site == file).count(),
            "{file} takes a stamp only in its own sites"
        );
    }
    // A package's revocation and its clearance decide under the broker's lock, and their words
    // have no observable to read the order from, so the order is read from the source: the stamp
    // stands before the words and before the notice that holds them.
    let binder = sources
        .iter()
        .find(|(path, _)| path.ends_with("src/broker/binder.rs"))
        .map(|(_, text)| production_part(text))
        .expect("the binder's source");
    for function in ["apply_revocation", "revoked_settled"] {
        let body = function_body(&binder, function);
        for later in ["format!(", "AdapterNotice{"] {
            assert!(
                code_of(&body).contains(later),
                "`{function}` builds the words with `{later}`"
            );
            assert!(
                stamp_precedes(&body, later),
                "`{function}` reads the stamp before it reaches `{later}`"
            );
        }
    }
    // The three sites that queue a notice read the stamp before the step that chooses or builds
    // the notice, and the cases of those sites see the queue and nothing else: a read that moved
    // after that step but still stood before the push would pass them. So the order is read from
    // the source here as well: the broker chooses the turn that ended on the bridge, the stream
    // names the turn in its entry, and the session makes the command's notice.
    for (file, function, later) in [
        ("src/broker/bridge.rs", "observe_bridge", "completed_turn("),
        (
            "src/broker/stream.rs",
            "read_marked_upstream_frame",
            "instance.note_turn(HistoryKind::TurnEnded",
        ),
        ("src/session.rs", "command_failed", "CommandCompleted"),
    ] {
        let text = sources
            .iter()
            .find(|(path, _)| path.ends_with(file))
            .map(|(_, text)| production_part(text))
            .unwrap_or_else(|| panic!("the source of {file}"));
        let body = function_body(&text, function);
        assert!(
            code_of(&body).contains(later),
            "`{function}` reaches `{later}`"
        );
        assert!(
            stamp_precedes(&body, later),
            "`{function}` reads the stamp before it reaches `{later}`"
        );
    }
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
            null_cells(&path, "question_events", sequence),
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

/// A journal in `directory` that holds one stamped host event and one question, each with
/// sequence 1, the host event stamped at `host_ms` and the question at `reading_ms`, and a
/// notification with sequence 2.
fn session_holding_one_of_each(directory: &Path, host_ms: u64, reading_ms: u64) -> Journal {
    let path = directory.join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    journal
        .record_session_event(
            &SessionEventNotice::TurnCompleted {
                turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            },
            0,
            TimestampMs::new(1_000),
            Some(order_stamp(host_ms)),
        )
        .expect("the host event is recorded");
    journal
        .record_host_events([&a_notification()], TimestampMs::new(1_000))
        .expect("the notification is recorded");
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
    let journal = session_holding_one_of_each(first.path(), 4_000, 5_000);
    let other = session_holding_one_of_each(second.path(), 4_500, 6_000);

    assert!(
        journal.host_event(1).expect("reads").is_some(),
        "the host event with sequence 1 is there"
    );
    assert_eq!(
        host_held(&journal, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 4_000)),
        "the host event is read by its own row, and not by the question's with the same sequence"
    );
    assert_eq!(
        held(&journal, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 5_000)),
        "the question with the same sequence is read by its own row"
    );
    assert_eq!(
        host_held(&journal, 2),
        None,
        "a notification beside them is stamped by no one, and reads none"
    );
    assert_eq!(
        host_held(&other, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 4_500)),
        "the second session's host event with sequence 1 is read from its own journal"
    );
    assert_eq!(
        held(&other, 1),
        Some((ORDER_STAMP_BOOT_EPOCH, 6_000)),
        "and so is its question"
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
    #[cfg(unix)]
    let serving = shutdown::Shutdown::new(&temp, &runtime, Some(serving));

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

// The notices that a package's revocation and the session's own work make, and what the journal
// keeps of their stamps.
//
// A notice is stamped where it is decided, before its words exist and before it waits in a queue,
// and it keeps that stamp until the journal takes it. These cases show where each site reads the
// order counter, and what each of the two writers stores.

/// What a journal says about the stamp of one host event: the boot's identity and the reading, or
/// nothing.
fn host_held(journal: &Journal, sequence: u64) -> Option<(u64, u64)> {
    journal
        .host_event_evidence(sequence)
        .expect("the journal reads the row")
        .map(|evidence| (evidence.boot_epoch(), evidence.boot_ms()))
}

/// What the host events at sequences 1, 2, and so on read as. The case compares one of these with
/// the one it expects, so a failed comparison is the case's own assertion.
#[derive(Debug, PartialEq)]
struct HostStamps {
    /// The reading of each event's stamp as the journal that wrote it reads it.
    as_written: Vec<Option<(u64, u64)>>,
    /// The same after the feed is replayed.
    after_a_replay: Vec<Option<(u64, u64)>>,
    /// How many events the replayed feed holds.
    events_in_the_feed: usize,
    /// For each event, whether the file's own cell of the epoch and of the reading is NULL (both
    /// or neither: the reader's `None` also means cells that are malformed or half filled).
    null_cells: Vec<(bool, bool)>,
    /// The same readings from the journal opened anew once the writer is gone.
    after_a_close: Vec<Option<(u64, u64)>>,
}

/// Reads the host events at sequences 1 to `count`: as the journal that wrote them reads them,
/// after the feed is replayed, from the file's own cells, and from the journal opened anew once
/// the writer is gone.
fn observed_host_stamps(journal: Journal, path: &Path, count: u64) -> HostStamps {
    let sequences = 1..=count;
    let read = |journal: &Journal| -> Vec<Option<(u64, u64)>> {
        sequences
            .clone()
            .map(|sequence| host_held(journal, sequence))
            .collect()
    };
    let as_written = read(&journal);
    let events_in_the_feed = journal.host_events().expect("the feed replays").len();
    let after_a_replay = read(&journal);
    let cells = sequences
        .clone()
        .map(|sequence| null_cells(path, "host_events", sequence))
        .collect();
    drop(journal);
    let reopened = Journal::open_existing(path).expect("the closed journal opens again");
    HostStamps {
        as_written,
        after_a_replay,
        events_in_the_feed,
        null_cells: cells,
        after_a_close: read(&reopened),
    }
}

/// What `observed_host_stamps` returns for events whose stamps hold the listed readings, or none.
fn host_stamps_holding(readings: &[Option<u64>]) -> HostStamps {
    let held: Vec<Option<(u64, u64)>> = readings
        .iter()
        .map(|reading| reading.map(|reading| (ORDER_STAMP_BOOT_EPOCH, reading)))
        .collect();
    HostStamps {
        as_written: held.clone(),
        after_a_replay: held.clone(),
        events_in_the_feed: readings.len(),
        null_cells: readings
            .iter()
            .map(|reading| (reading.is_none(), reading.is_none()))
            .collect(),
        after_a_close: held,
    }
}

/// A broker with an in-memory ledger, and the admissions and package sources it is handed, as a
/// worker's own is.
struct Admitting {
    broker: Arc<Broker>,
    packages: tempfile::TempDir,
    admissions: Admissions,
    sources: ConnectorSources,
}

impl Admitting {
    fn around(broker: Arc<Broker>) -> Self {
        Self {
            broker,
            packages: tempfile::tempdir().expect("a directory on the internal disk"),
            admissions: Admissions::new(),
            sources: ConnectorSources::new(),
        }
    }

    fn open() -> Self {
        Self::around(Arc::new(
            Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"),
        ))
    }

    fn hand_over(&self, snapshot: Snapshot) -> FrameId {
        catalogue::hand_over(&self.admissions, &self.sources, &self.broker, snapshot)
    }

    /// Admits a package and binds one instance to it, in round 1, which no revocation touches.
    fn bound(&self) -> AdmittedPackage {
        let source = fixture::package(
            self.packages.path(),
            Path::new(fixture::FORWARDER),
            &fixture::Shape::claude_code(),
        )
        .expect("the package is written");
        let package = catalogue::admitted(&source);
        let frame = self.hand_over(Snapshot::admitting(1, vec![package.clone()]));
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([1; 16]));
        self.broker
            .register_instance(instance, IntegrationMode::NativeBridge, None, None)
            .expect("the instance is registered");
        self.broker
            .bind(
                BrokerBindingId::new(Uuid::from_bytes([101; 16])),
                instance,
                source.package_digest,
                frame,
                MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: Digest256::from_bytes(fixture::QUALIFIED_DIGEST),
                },
                kr_ipc::now_ms(),
            )
            .expect("the package is bound");
        package
    }

    /// A round in which the package's release is revoked, under the policy that only warns.
    fn revoke(&self, round: u64, package: &AdmittedPackage) {
        self.hand_over(Snapshot {
            policy: RevocationPolicy::WarnOnly,
            releases: vec![ReleaseState {
                revocation: Nullable::some(AdmissionRevocation {
                    reason: "compromised".to_owned(),
                    revoked_at: TimestampMs::new(5),
                    statement: "Do not run this release.".to_owned(),
                }),
                ..catalogue::release_of(package)
            }],
            ..Snapshot::admitting(round, Vec::new())
        });
    }

    /// A round in which the package's release no longer stands revoked.
    fn clear(&self, round: u64, package: &AdmittedPackage) {
        self.hand_over(Snapshot::admitting(round, vec![package.clone()]));
    }
}

/// Writes each notice a broker queued to the journal as the worker's service does, with the stamp
/// the notice holds.
fn write_adapter_notices(journal: &mut Journal, notices: &[AdapterNotice]) {
    for notice in notices {
        journal
            .record_adapter_event(
                notice.plugin_id.as_str(),
                notice.transition,
                &notice.text,
                0,
                TimestampMs::new(1_000),
                notice.stamp,
            )
            .expect("the revocation's event is recorded");
    }
}

/// A revocation of the release a binding is on, and then its clearance, as the broker queues them
/// with a clock that records its reads. Returns what the clock was read for after each round.
fn revoked_and_cleared(clock: &WatchedClock, admitting: &Admitting) -> (Vec<AdapterNotice>, usize) {
    let package = admitting.bound();
    assert!(
        clock.reads().is_empty(),
        "a release that no revocation touches reads no stamp"
    );
    admitting.revoke(2, &package);
    let revoked = admitting.broker.take_notices();
    let reads_after_the_revocation = clock.reads().len();
    admitting.clear(3, &package);
    let mut notices = revoked;
    notices.extend(admitting.broker.take_notices());
    (notices, reads_after_the_revocation)
}

#[test]
fn a_revocation_and_its_clearance_each_read_the_order_counter_once_and_keep_the_reading() {
    let clock = WatchedClock::new(None);
    let admitting = Admitting::open();
    admitting.broker.set_order_clock(order_clock(clock.clone()));
    let (notices, reads_after_the_revocation) = revoked_and_cleared(&clock, &admitting);

    assert_eq!(
        reads_after_the_revocation, 1,
        "the revocation reads the order counter once"
    );
    assert_eq!(
        clock.reads().len(),
        2,
        "the clearance reads it once, and the arm that calls it reads none of its own"
    );
    assert_eq!(notices.len(), 2, "one notice for each transition");
    assert_eq!(
        notices[0].transition,
        AdapterTransition::Revoked,
        "the revocation is first"
    );
    assert_eq!(
        notices[0].stamp,
        Some(order_stamp(WatchedClock::FIRST_READING)),
        "the revocation holds the reading its own read returned"
    );
    assert_eq!(
        notices[1].transition,
        AdapterTransition::Cleared,
        "the clearance follows"
    );
    assert_eq!(
        notices[1].stamp,
        Some(order_stamp(WatchedClock::FIRST_READING + 1)),
        "the clearance holds the reading of the read that was made for it"
    );
}

#[test]
fn the_stamps_of_a_revocation_and_its_clearance_are_stored_and_read_back() {
    let clock = WatchedClock::new(None);
    let admitting = Admitting::open();
    admitting.broker.set_order_clock(order_clock(clock.clone()));
    let (notices, _) = revoked_and_cleared(&clock, &admitting);

    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    write_adapter_notices(&mut journal, &notices);
    assert_eq!(
        observed_host_stamps(journal, &path, 2),
        host_stamps_holding(&[
            Some(WatchedClock::FIRST_READING),
            Some(WatchedClock::FIRST_READING + 1),
        ]),
        "each notice's row holds the reading its decision made, as written, after a replay, in its \
         own cells and after a read of the closed journal"
    );
}

#[test]
fn a_notification_and_the_notices_made_where_no_clock_was_set_read_no_stamp() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    // A notification is recorded by the side-effect writer, which stamps nothing.
    journal
        .record_host_events([&a_notification()], TimestampMs::new(1_000))
        .expect("the notification is recorded");
    // A revocation that a broker no service owns decided: it has no clock to read.
    let admitting = Admitting::open();
    let package = admitting.bound();
    admitting.revoke(2, &package);
    let unclocked = admitting.broker.take_notices();
    assert_eq!(unclocked.len(), 1, "the broker queued its notice");
    assert_eq!(unclocked[0].stamp, None, "which holds no stamp");
    write_adapter_notices(&mut journal, &unclocked);
    // A turn that was queued with none.
    let queue = SessionNotices::default();
    queue.push(
        SessionEventNotice::TurnCompleted {
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
        },
        None,
    );
    let (turn, stamp) = queue.front().expect("the turn is queued");
    assert_eq!(stamp, None, "and that notice holds none either");
    journal
        .record_session_event(&turn, 0, TimestampMs::new(1_000), stamp)
        .expect("the turn is recorded");
    // And one that holds a stamp, beside them, to show that the others are not read as it.
    journal
        .record_session_event(&turn, 0, TimestampMs::new(1_000), Some(order_stamp(55)))
        .expect("the stamped turn is recorded");
    assert_eq!(
        observed_host_stamps(journal, &path, 4),
        host_stamps_holding(&[None, None, None, Some(55)]),
        "the notification and the two notices made with no stamp read none, and the stamped turn \
         beside them reads its own"
    );
}

/// An agent's signal row is made with no stamp: it holds digests and a process identity and no
/// words of the work. The journal keeps the row with neither column, replays it, and reads it as
/// having no stamp, beside a row of the same kind that holds one.
#[test]
fn a_row_of_an_agents_signal_is_kept_with_no_stamp_and_read_as_having_none() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    let signal = SessionEventNotice::AgentSignal(kr_protocol::signal::AgentSignalNotice {
        process: kr_protocol::identity::ProcessStartIdentity::new(
            41,
            kr_protocol::identity::ProcessStartSource::LinuxProcStat,
            9,
        ),
        source: Digest256::from_bytes([1; 32]),
        change: kr_protocol::signal::AgentSignalChange::Waiting,
        product: Nullable(Some(kr_protocol::signal::SignalAgent::ClaudeCode)),
        terminal: true,
        typed: false,
    });
    journal
        .record_session_event(&signal, 0, TimestampMs::new(1_000), None)
        .expect("the signal row is recorded");
    journal
        .record_session_event(&signal, 0, TimestampMs::new(1_001), Some(order_stamp(55)))
        .expect("the stamped signal row is recorded");
    assert_eq!(
        observed_host_stamps(journal, &path, 2),
        host_stamps_holding(&[None, Some(55)]),
        "the row made with no stamp reads none, and the one beside it reads its own"
    );
}

// The stamps of the turn that ended and the command that failed, and the two writers.

/// Runs `write` on a journal that is held once its statement is committed, and returns the journal
/// with what a journal opened anew reads of the host event at `sequence` while the writer is held:
/// what a worker that ended there leaves is the committed file.
fn host_row_while_held(
    mut journal: Journal,
    path: &Path,
    write: Box<dyn FnOnce(&mut Journal) + Send>,
    sequence: u64,
) -> (Journal, Option<(u64, u64)>) {
    let (arrived, let_go) = journal.stall_after_event_write();
    let writer = std::thread::spawn(move || {
        write(&mut journal);
        journal
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(async { tokio::time::timeout(Duration::from_secs(60), arrived).await })
        .expect("the writer reached the point after its statement")
        .expect("the writer reports its arrival");
    let row = host_held(
        &Journal::open_existing(path).expect("the journal opens anew"),
        sequence,
    );
    drop(let_go);
    (writer.join().expect("the writer ends"), row)
}

#[test]
fn a_committed_turn_row_and_a_committed_revocation_row_hold_both_columns_when_the_writer_stops() {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let journal = Journal::open(&path).expect("the journal opens");

    let (journal, turn) = host_row_while_held(
        journal,
        &path,
        Box::new(|journal| {
            journal
                .record_session_event(
                    &SessionEventNotice::TurnCompleted {
                        turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
                    },
                    0,
                    TimestampMs::new(1_000),
                    Some(order_stamp(9_100)),
                )
                .expect("the turn is recorded");
        }),
        1,
    );
    assert_eq!(
        turn,
        Some((ORDER_STAMP_BOOT_EPOCH, 9_100)),
        "the row the turn's statement committed holds both columns"
    );
    let (_journal, revocation) = host_row_while_held(
        journal,
        &path,
        Box::new(|journal| {
            journal
                .record_adapter_event(
                    "kalareach/claude-code",
                    AdapterTransition::Revoked,
                    "the words",
                    0,
                    TimestampMs::new(1_000),
                    Some(order_stamp(9_200)),
                )
                .expect("the revocation is recorded");
        }),
        2,
    );
    assert_eq!(
        revocation,
        Some((ORDER_STAMP_BOOT_EPOCH, 9_200)),
        "the row the revocation's statement committed holds both columns"
    );
}

// The turn that ends on the stream of a gateway connection.

/// A terminal's conversation over a gateway connection that the case drives by hand: what the
/// terminal sends goes in through the owner's client end, what the server says through its
/// upstream end. No process runs: the connection is made on the broker's own tables.
#[cfg(unix)]
mod streaming {
    use std::sync::Arc;

    use kr_protocol::broker::IntegrationMode;
    use kr_protocol::gateway::NativeFraming;
    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
    use kr_protocol::ids::{
        ApplicationInstanceId, BrokerBindingId, EnvironmentId, UpstreamRequestId,
    };
    use kr_protocol::scalars::{Digest256, TimestampMs, Uuid};
    use kr_worker::broker::binder::MatchedExecutable;
    use kr_worker::broker::catalogue::{Admissions, testing};
    use kr_worker::broker::connectors::{
        ConnectorSources, InstalledConnector, QualifiedExecutable, fixture,
    };
    use kr_worker::broker::{
        Broker, BrokerTransport, Carried, Credential, Duplex, Framing, ManagedProcess,
        TransportHandle,
    };

    const NOW: TimestampMs = TimestampMs::new(10);
    const START: &str = r#"{"id":1,"method":"thread/start","params":{}}"#;

    fn instance() -> ApplicationInstanceId {
        ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
    }

    fn process() -> ProcessStartIdentity {
        ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900)
    }

    fn executable() -> Digest256 {
        Digest256::from_bytes([3; 32])
    }

    fn turn_event(method: &str, thread: &str, turn: &str) -> String {
        format!(
            r#"{{"method":"{method}","params":{{"threadId":"{thread}","turn":{{"id":"{turn}"}}}}}}"#
        )
    }

    /// One instance bound to the answering Codex-shaped test package, with a connection open on its
    /// tables and an owner over two pipes.
    struct Conversation {
        owner: Arc<Duplex>,
        _upstream: tokio::io::DuplexStream,
        _client: tokio::io::DuplexStream,
        _writes: tokio::task::JoinHandle<()>,
        _packages: tempfile::TempDir,
    }

    impl Conversation {
        fn open(broker: &Arc<Broker>) -> Self {
            let packages = tempfile::tempdir().expect("a directory on the internal disk");
            let shape = fixture::Shape::codex_backend_answering();
            let mut source = fixture::package(
                packages.path(),
                std::path::Path::new(fixture::FORWARDER),
                &shape,
            )
            .expect("the package is written");
            source.qualified = vec![QualifiedExecutable {
                digest: executable(),
                version: fixture::GATEWAY_QUALIFIED_VERSION.to_owned(),
            }];
            let connector = InstalledConnector::read(source.clone()).expect("the package is read");
            let admissions = Admissions::new();
            let sources = ConnectorSources::new();
            let frame = testing::admit(
                &admissions,
                &sources,
                broker,
                vec![testing::admitted(&source)],
                1,
            );
            broker
                .register_instance(
                    instance(),
                    IntegrationMode::Gateway,
                    None,
                    Some(ManagedProcess::new(
                        instance(),
                        process(),
                        TransportHandle {
                            transport: BrokerTransport::PrivateSocket,
                            application_instance_id: instance(),
                            executable_digest: executable(),
                            process: process(),
                        },
                        Credential::from_bytes([9; 32]),
                        TimestampMs::new(1),
                    )),
                )
                .expect("the instance is registered");
            broker
                .bind(
                    BrokerBindingId::new(Uuid::from_bytes([7; 16])),
                    instance(),
                    source.package_digest,
                    frame,
                    MatchedExecutable {
                        path: "/usr/local/bin/codex".to_owned(),
                        digest: executable(),
                    },
                    NOW,
                )
                .expect("the package is bound");
            broker
                .withhold_thread(instance())
                .expect("the instance withholds its thread");
            let tables = broker
                .pin_compiled(instance(), &connector, &executable())
                .expect("the compiled tables are pinned");
            let connection = broker
                .open_native_connection(
                    instance(),
                    &[9; 32],
                    &process(),
                    &connector.plugin_id(),
                    &tables.protocol_version,
                )
                .expect("a native connection opens");
            let (upstream_here, upstream) = tokio::io::duplex(1 << 20);
            let (client_here, client) = tokio::io::duplex(1 << 20);
            let (owner, writes) = Duplex::new(
                Arc::clone(broker),
                connection,
                Framing::new(NativeFraming::JsonLines),
                upstream_here,
                client_here,
                EnvironmentId::new(Uuid::from_bytes([4; 16])),
                "agent-user",
            );
            let dispatch = owner.dispatch().expect("the connection has a dispatch");
            broker.bind_connection_dispatch(connection, dispatch.clone());
            broker
                .bind_dispatch(instance(), dispatch)
                .expect("the instance has a transport");
            Self {
                owner,
                _upstream: upstream,
                _client: client,
                _writes: tokio::spawn(writes),
                _packages: packages,
            }
        }

        /// The terminal sends a request the server has not answered.
        async fn terminal_asks(&self, frame: &str) -> UpstreamRequestId {
            match self
                .owner
                .from_client(frame.as_bytes(), NOW)
                .await
                .expect("the request is carried")
            {
                Carried::ClientRequest {
                    upstream_request_id,
                    ..
                } => upstream_request_id,
                other => panic!("not a request of the terminal's: {other:?}"),
            }
        }

        /// The server says something, in its own words.
        async fn server_says(&self, frame: &str) {
            self.owner
                .from_upstream(frame.as_bytes(), NOW)
                .await
                .expect("the frame is carried");
        }
    }

    /// The terminal selects `thread-1`, the server starts the turn `turn-1` in it, and then says
    /// that the turn completed, over a connection of `broker`.
    pub async fn a_turn_that_runs_and_ends(broker: &Arc<Broker>) {
        let conversation = Conversation::open(broker);
        let selecting = conversation.terminal_asks(START).await;
        let answer = format!(
            r#"{{"id":{},"result":{{"thread":{{"id":"thread-1"}}}}}}"#,
            selecting.as_str()
        );
        conversation.server_says(&answer).await;
        conversation
            .server_says(&turn_event("turn/started", "thread-1", "turn-1"))
            .await;
        conversation
            .server_says(&turn_event("turn/completed", "thread-1", "turn-1"))
            .await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_ended_on_the_stream_is_stamped_once_before_it_is_queued() {
    let notices = Arc::new(SessionNotices::default());
    let clock = WatchedClock::new(Some(Arc::clone(&notices)));
    let broker =
        Arc::new(Broker::open(None, session(), JournalHealth::shared()).expect("a broker"));
    broker.set_session_notices(Arc::clone(&notices));
    broker.set_order_clock(order_clock(clock.clone()));
    streaming::a_turn_that_runs_and_ends(&broker).await;

    assert_eq!(
        clock.reads(),
        [kr_worker::testing::OrderRead {
            reading: WatchedClock::FIRST_READING,
            queue_was_empty: Some(true),
        }],
        "the order counter is read once for the turn's end, and before the notice is queued"
    );
    assert_eq!(
        notices.front(),
        Some((
            SessionEventNotice::TurnCompleted {
                turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            },
            Some(order_stamp(WatchedClock::FIRST_READING))
        )),
        "the queued notice holds the reading that was taken for it"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stamp_of_a_turn_that_ended_on_the_stream_is_stored_and_read_back() {
    let notices = Arc::new(SessionNotices::default());
    let clock = WatchedClock::new(Some(Arc::clone(&notices)));
    let broker =
        Arc::new(Broker::open(None, session(), JournalHealth::shared()).expect("a broker"));
    broker.set_session_notices(Arc::clone(&notices));
    broker.set_order_clock(order_clock(clock.clone()));
    streaming::a_turn_that_runs_and_ends(&broker).await;

    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let path = directory.path().join("journal.sqlite");
    let mut journal = Journal::open(&path).expect("the journal opens");
    let (notice, stamp) = notices.front().expect("the turn is queued");
    journal
        .record_session_event(&notice, 0, TimestampMs::new(1_000), stamp)
        .expect("the turn is recorded");
    assert_eq!(
        observed_host_stamps(journal, &path, 1),
        host_stamps_holding(&[Some(WatchedClock::FIRST_READING)]),
        "the turn's row holds the reading its decision made, as written, after a replay, in its \
         own cells and after a read of the closed journal"
    );
}

// The notices of a service that owns a session.

/// A worker's service over a session whose shell waits, serving its endpoint as the worker does
/// (so the task that writes the broker's notices to the journal runs), with the shared clock the
/// caller gives the runtime, which the service reads its order counter from. The fields end in the
/// order they stand in: the runtime is closed, the serving ends, then the service and the session.
struct Served {
    #[cfg(unix)]
    _serving: shutdown::Shutdown,
    // Windows owns the shell through its job.
    #[cfg(not(unix))]
    _serving: kr_ipc::testing::Serving,
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    journal: PathBuf,
    _host: kr_ipc::testing::TempHost,
}

fn service_over_a_waiting_session(clock: Arc<dyn SharedClock>) -> Served {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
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
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("while true; do sleep 1; done"),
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
    let runtime = Arc::new(SessionRuntime::start(session, clock).expect("starts the runtime"));
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint,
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
    #[cfg(unix)]
    let serving = shutdown::Shutdown::new(&temp, &runtime, Some(serving));
    Served {
        _serving: serving,
        service,
        runtime,
        journal: journal_path,
        _host: temp,
    }
}

/// What the journal at `path` says about the stamp of the first host event of `kind`, once the
/// service has written it: the stamp of that row, read as the journal reads a row. The wait is
/// for the ROW, so a row that holds no stamp is returned as it is, and a service that writes none
/// returns `None` after the bound.
fn written_host_event(path: &Path, kind: &str) -> Option<Option<(u64, u64)>> {
    let journal = Journal::open_existing(path).expect("the journal opens");
    let began = Instant::now();
    loop {
        if let Some((sequence, _)) = journal
            .host_events_after(0, 100)
            .expect("the feed reads")
            .into_iter()
            .find(|(_, event)| event.kind == kind)
        {
            return Some(host_held(&journal, sequence));
        }
        if began.elapsed() > Duration::from_secs(60) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A command that finished with a status other than nought, as the shell's hook reports it.
fn a_failed_command(session_id: SessionId) -> kr_protocol::root::RootCommandBlockParams {
    kr_protocol::root::RootCommandBlockParams {
        session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(1),
        command: "false".to_owned(),
        started_at_ms: TimestampMs::new(1_700_000_000_000),
        duration_ms: Nullable::null(),
        exit_status: Nullable::some(U64::new(3)),
        cwd: "/tmp".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_notices_a_service_makes_hold_both_columns() {
    let clock = WatchedClock::new(None);
    // The epoch the service stamps with is its own boot's, which it takes from the identity its
    // binding names, as this does.
    let boot_epoch =
        kr_ipc::identity::boot_epoch(&kr_ipc::identity::boot_identity().expect("a boot identity"))
            .expect("a boot epoch")
            .get();
    let served = service_over_a_waiting_session(Arc::clone(&clock) as Arc<dyn SharedClock>);

    // A package's revocation, which the service's own broker decides and the service's own task
    // writes to the journal: nothing here takes the notice out of the broker.
    let admitting = Admitting::around(Arc::clone(served.service.broker()));
    let package = admitting.bound();
    admitting.revoke(2, &package);
    let revocation = written_host_event(&served.journal, kr_worker::journal::ADAPTER_REVOKED);
    assert!(
        revocation.is_some_and(
            |stored| stored.is_some_and(|(epoch, reading)| epoch == boot_epoch
                && clock.reads().iter().any(|read| read.reading == reading))
        ),
        "a revocation the service's broker decided is written by the service with a reading of \
         the service's clock: {revocation:?} of {:?}",
        clock.reads()
    );

    // A command that failed, which the service's session decides: its journal takes it at once.
    let session_id = served.runtime.session().id();
    served
        .runtime
        .session()
        .feed_command_block(a_failed_command(session_id));
    let command = written_host_event(&served.journal, kr_worker::journal::COMMAND_COMPLETED);
    assert!(
        command.is_some_and(
            |stored| stored.is_some_and(|(epoch, reading)| epoch == boot_epoch
                && clock.reads().iter().any(|read| read.reading == reading))
        ),
        "a command that failed in the service's session holds a reading of the service's clock: \
         {command:?} of {:?}",
        clock.reads()
    );
}
