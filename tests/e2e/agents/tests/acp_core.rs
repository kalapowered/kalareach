//! The ACP client core played against the two stand-in agents over real pipes: the handshake, the
//! forms of a line over the frame bound, the refusal of a method the client did not offer, and the
//! text rule, each for the Qoder-shaped and the Gemini-shaped agent. The stand-in's record shows
//! what the core wrote, so a case reads both ends of the pipe.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-12.27 | a request for a file or terminal operation is answered `-32601` and reaches no consumer, so nothing runs |

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use kr_e2e_agents::acp_agent::{RECORD_FILE, SCRIPT_FILE, Shape};
use kr_plugin_sdk::acp::{AcpDialect, AcpMember, AcpToolKind};
use kr_transport::clock::SystemContinuousClock;
use kr_worker::acp::approval::Decision;
use kr_worker::acp::core::{Config, Core, Event, Refusal};
use kr_worker::acp::link::Link;
use kr_worker::acp::text::TextRefusal;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// The program that stands in for Qoder CLI.
const QODER: &str = env!("CARGO_BIN_EXE_acp-qoder-stand-in");

/// The program that stands in for the interpreter that runs Gemini CLI.
const GEMINI_NODE: &str = env!("CARGO_BIN_EXE_acp-gemini-stand-in-node");

/// How long a case waits for an event that must come.
const WITHIN: Duration = Duration::from_secs(10);

const ENDED_OVERSIZE: &str = "an oversized message that could not be read";

/// A line over a megabyte of the given form, under the given request id.
fn oversize(form: &str, id: &str) -> Value {
    json!({ "oversize": { "form": form, "id": id, "bytes": 1_100_000 } })
}

/// A script with one turn. The agent goes on waiting for the client's answer to a request after a
/// cancel, as both agents do when the request is an approval.
fn turn(steps: &[Value]) -> Value {
    json!({ "turns": [steps], "cancel": "wait" })
}

fn member(shape: Shape) -> AcpMember {
    AcpMember {
        protocol_version: 1,
        dialect: match shape {
            Shape::Qoder => AcpDialect::Qoder,
            Shape::Gemini => AcpDialect::Gemini,
        },
        allowed_kinds: vec![AcpToolKind::Read, AcpToolKind::Edit, AcpToolKind::Execute],
        text_prefixes: vec!["/".to_owned(), "$".to_owned()],
    }
}

/// A stand-in started with a script, and the core joined to its pipes.
struct Stood {
    link: Link<BufReader<ChildStdout>, ChildStdin>,
    child: Child,
    directory: tempfile::TempDir,
}

impl Stood {
    /// Starts the stand-in of `shape` with `script`, and the core with the version the agent must
    /// report. No frame has gone either way yet.
    fn start(shape: Shape, script: &Value, expected_version: &str) -> Self {
        let directory = tempfile::tempdir().expect("a working directory");
        std::fs::write(directory.path().join(SCRIPT_FILE), script.to_string()).expect("the script");
        let mut command = match shape {
            Shape::Qoder => {
                let mut command = Command::new(QODER);
                command.arg("--acp");
                command
            }
            Shape::Gemini => {
                let package = directory.path().join("gemini.js");
                std::fs::copy(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/support/acp-gemini-package/gemini.js"),
                    &package,
                )
                .expect("the main file of the package");
                let mut command = Command::new(GEMINI_NODE);
                command.arg(&package).arg("--acp");
                command
            }
        };
        let mut child = command
            .current_dir(directory.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("the stand-in starts");
        let input = child.stdin.take().expect("its standard input");
        let output = child.stdout.take().expect("its standard output");
        let clock = Arc::new(SystemContinuousClock::new());
        let core = Core::new(
            Config {
                cwd: "/work".to_owned(),
                member: member(shape),
                expected_version: expected_version.to_owned(),
            },
            kr_transport::clock::ContinuousClock::now(&*clock),
        );
        Self {
            link: Link::new(BufReader::new(output), input, core, clock),
            child,
            directory,
        }
    }

    /// Starts the stand-in and runs the handshake to its end.
    async fn open(shape: Shape, script: &Value) -> Self {
        let mut agent = Self::start(shape, script, shape.version());
        let ready = agent.event().await;
        assert!(
            matches!(ready, Some(Event::Ready { .. })),
            "{shape:?}: the session opens, not {ready:?}"
        );
        agent
    }

    /// The next event, or none after the one that ended the agent.
    async fn event(&mut self) -> Option<Event> {
        tokio::time::timeout(WITHIN, self.link.next_event())
            .await
            .expect("an event within the time")
            .expect("the pipes read and write")
    }

    /// Sends a prompt and returns its request id.
    async fn prompt(&mut self, text: &str) -> u64 {
        let id = self.link.core().submit(text).expect("a prompt");
        self.link.flush().await.expect("the prompt is written");
        id
    }

    /// Everything the turn does, up to the reply to its prompt.
    async fn events_to_the_reply(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = self.event().await.expect("the agent has not ended");
            let done = matches!(event, Event::PromptReply { .. });
            events.push(event);
            if done {
                return events;
            }
        }
    }

    /// Reads until the agent is ended, and says why.
    async fn ended(&mut self) -> &'static str {
        loop {
            match self.event().await {
                Some(Event::Ended(why)) => return why,
                Some(_) => {}
                None => panic!("no event said why the agent ended"),
            }
        }
    }

    /// Closes the stand-in's input, waits for it to end and returns its record.
    async fn finish(self) -> Vec<Value> {
        let Self {
            link,
            mut child,
            directory,
        } = self;
        drop(link);
        tokio::time::timeout(WITHIN, child.wait())
            .await
            .expect("the stand-in ends when its input closes")
            .expect("the stand-in's status");
        std::fs::read_to_string(directory.path().join(RECORD_FILE))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a record line is json"))
            .collect()
    }
}

/// The record's lines of what the stand-in received, of one kind.
fn received<'a>(record: &'a [Value], what: &str) -> Vec<&'a Value> {
    record
        .iter()
        .filter(|line| line["received"] == what)
        .collect()
}

/// The text of each `agent_message_chunk` update among `events`.
fn said(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Update(update) if update["sessionUpdate"] == "agent_message_chunk" => {
                update["content"]["text"].as_str().map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

fn shown_and_skipped(events: &[Event]) -> usize {
    events
        .iter()
        .map(|event| match event {
            Event::Notice(_) => 1,
            Event::NoticesSkipped(count) => *count as usize,
            _ => 0,
        })
        .sum()
}

async fn each_shape_opens_a_session_and_an_agent_version_other_than_the_binding_ends_the_agent(
    shape: Shape,
) {
    let mut agent = Stood::start(shape, &json!({}), shape.version());
    let Some(Event::Ready {
        agent_name,
        agent_version,
    }) = agent.event().await
    else {
        panic!("{shape:?}: the session opens");
    };
    assert_eq!(agent_name.as_deref(), Some(shape.name()));
    assert_eq!(agent_version.as_deref(), Some(shape.version()));
    let record = agent.finish().await;
    let methods: Vec<_> = received(&record, "request")
        .iter()
        .map(|line| line["method"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(methods, ["initialize", "session/new"], "{shape:?}");

    let script = json!({ "version": "9.9.9" });
    let mut agent = Stood::start(shape, &script, shape.version());
    assert!(
        agent.ended().await.contains("version other than"),
        "{shape:?}"
    );
    let record = agent.finish().await;
    assert_eq!(
        received(&record, "request").len(),
        1,
        "{shape:?}: no session is asked for of an agent that reports another version"
    );
}

async fn an_approval_over_a_megabyte_is_answered_cancelled_and_the_turn_is_cancelled(shape: Shape) {
    let script = turn(&[
        oversize("approval", "0"),
        json!({ "say": "after" }),
        json!({ "end": "end_turn" }),
    ]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    let events = agent.events_to_the_reply().await;
    assert!(
        matches!(events.first(), Some(Event::Notice(_))),
        "{shape:?}: the person is told, {events:?}"
    );
    assert_eq!(said(&events), ["after"], "{shape:?}: the turn goes on");
    let record = agent.finish().await;
    let lines: Vec<_> = record
        .iter()
        .filter(|line| line["received"] == "response" || line["received"] == "notification")
        .collect();
    assert_eq!(lines.len(), 2, "{shape:?}: {lines:?}");
    assert_eq!(lines[0]["id"], 0);
    assert_eq!(lines[0]["outcome"], "cancelled", "{shape:?}");
    assert_eq!(lines[1]["method"], "session/cancel", "{shape:?}");
}

async fn a_repeated_id_0_or_an_id_with_a_leading_zero_ends_the_agent(shape: Shape) {
    let repeated = turn(&[oversize("approval", "0"), oversize("approval", "0")]);
    let mut agent = Stood::open(shape, &repeated).await;
    agent.prompt("go").await;
    assert_eq!(
        agent.ended().await,
        ENDED_OVERSIZE,
        "{shape:?}: a repeated 0"
    );
    let record = agent.finish().await;
    assert_eq!(
        received(&record, "response").len(),
        1,
        "{shape:?}: only the first 0 is answered"
    );

    let leading_zero = turn(&[oversize("approval", "07")]);
    let mut agent = Stood::open(shape, &leading_zero).await;
    agent.prompt("go").await;
    assert_eq!(agent.ended().await, ENDED_OVERSIZE, "{shape:?}: 07");
    let record = agent.finish().await;
    assert!(
        received(&record, "response").is_empty(),
        "{shape:?}: 07 selects no request to answer"
    );
}

async fn an_oversized_update_is_skipped_and_the_next_update_still_arrives(shape: Shape) {
    let script = turn(&[
        oversize("update", "0"),
        json!({ "say": "after" }),
        json!({ "end": "end_turn" }),
    ]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    let events = agent.events_to_the_reply().await;
    assert!(
        matches!(events.first(), Some(Event::Notice(_))),
        "{shape:?}: the person is told, {events:?}"
    );
    assert_eq!(said(&events), ["after"], "{shape:?}");
    let record = agent.finish().await;
    assert!(
        received(&record, "response").is_empty() && received(&record, "notification").is_empty(),
        "{shape:?}: a skipped update is answered with nothing and cancels nothing"
    );
}

async fn an_oversized_line_of_any_other_kind_ends_the_agent(shape: Shape) {
    let script = turn(&[oversize("other", "0")]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    assert_eq!(agent.ended().await, ENDED_OVERSIZE, "{shape:?}");
    let record = agent.finish().await;
    assert!(
        received(&record, "response").is_empty(),
        "{shape:?}: a line that cannot be read is not answered"
    );
}

async fn kr_req_12_27_a_file_or_terminal_request_is_answered_method_not_found_and_reaches_no_consumer(
    shape: Shape,
) {
    let script = turn(&[
        json!({ "request": "fs/read_text_file" }),
        json!({ "request": "fs/write_text_file" }),
        json!({ "request": "terminal/create" }),
        json!({ "request": "x/unknown" }),
        json!({ "say": "after" }),
        json!({ "end": "end_turn" }),
    ]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    let events = agent.events_to_the_reply().await;
    assert!(
        events.iter().all(|event| matches!(
            event,
            Event::Notice(_) | Event::NoticesSkipped(_) | Event::PromptReply { .. }
        ) || matches!(event, Event::Update(update)
                if update["sessionUpdate"] == "agent_message_chunk")),
        "{shape:?}: a request for an operation reaches no consumer, {events:?}"
    );
    assert_eq!(said(&events), ["after"], "{shape:?}: the turn goes on");
    assert_eq!(shown_and_skipped(&events), 4, "{shape:?}: each is noticed");
    let record = agent.finish().await;
    let answers = received(&record, "response");
    assert_eq!(answers.len(), 4, "{shape:?}");
    for (number, answer) in answers.iter().enumerate() {
        assert_eq!(answer["id"], number, "{shape:?}");
        assert_eq!(answer["error"], -32601, "{shape:?}: {answer}");
    }
}

async fn a_line_that_is_not_json_and_a_message_for_another_session_are_not_taken(shape: Shape) {
    let other_update = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "another", "update": {
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "stray" } } } });
    let other_request = json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
        "params": { "sessionId": "another", "toolCall": { "toolCallId": "c1", "kind": "read" },
            "options": [{ "optionId": "proceed_once", "name": "Allow", "kind": "allow_once" }] } });
    let script = turn(&[
        json!({ "raw": "this is not json" }),
        json!({ "raw": other_update.to_string() }),
        json!({ "raw": other_request.to_string() }),
        json!({ "say": "after" }),
        json!({ "end": "end_turn" }),
    ]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    let events = agent.events_to_the_reply().await;
    assert_eq!(
        said(&events),
        ["after"],
        "{shape:?}: no stray text, {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Event::Approval { .. })),
        "{shape:?}: no approval of another session is shown"
    );
    assert_eq!(shown_and_skipped(&events), 3, "{shape:?}: each is noticed");
    let record = agent.finish().await;
    let answers = received(&record, "response");
    assert_eq!(answers.len(), 1, "{shape:?}: only the request is answered");
    assert_eq!(answers[0]["error"], -32602, "{shape:?}");
}

async fn a_text_that_starts_a_command_of_the_agent_never_reaches_it(shape: Shape) {
    let mut agent = Stood::open(shape, &json!({})).await;
    for text in ["/extensions install x", "  \u{feff}$ls"] {
        assert_eq!(
            agent.link.core().submit(text),
            Err(Refusal::Text(TextRefusal::AgentCommand)),
            "{shape:?}: submit {text:?}"
        );
        assert_eq!(
            agent.link.core().queue(text),
            Err(Refusal::Text(TextRefusal::AgentCommand)),
            "{shape:?}: queue {text:?}"
        );
    }
    agent.prompt("hello").await;
    agent.events_to_the_reply().await;
    let record = agent.finish().await;
    let prompts = received(&record, "request")
        .into_iter()
        .filter(|line| line["method"] == "session/prompt")
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 1, "{shape:?}: only the clean text is sent");
    assert_eq!(prompts[0]["prompt"][0]["text"], "hello", "{shape:?}");
}

async fn an_approval_the_person_accepts_is_answered_with_the_option_that_allows_it_once(
    shape: Shape,
) {
    let script = turn(&[
        json!({ "call": { "id": "c1", "kind": "execute" } }),
        json!({ "ask": "c1" }),
        json!({ "when": { "outcome": "allowed", "then": [{ "say": "ran" }] } }),
        json!({ "end": "end_turn" }),
    ]);
    let mut agent = Stood::open(shape, &script).await;
    agent.prompt("go").await;
    let (id, request) = loop {
        match agent.event().await {
            Some(Event::Approval { id, request }) => break (id, request),
            Some(_) => {}
            None => panic!("{shape:?}: the agent ended before it asked"),
        }
    };
    agent
        .link
        .core()
        .decide(id, &request, Decision::Accept)
        .expect("an accept of an execute request");
    agent.link.flush().await.expect("the answer is written");
    let events = agent.events_to_the_reply().await;
    assert_eq!(said(&events), ["ran"], "{shape:?}: the call was allowed");
    let record = agent.finish().await;
    let answers = received(&record, "response");
    assert_eq!(answers.len(), 1, "{shape:?}");
    assert_eq!(answers[0]["outcome"], "selected", "{shape:?}");
    assert_eq!(answers[0]["option"], "proceed_once", "{shape:?}");
}

/// Runs each case for the Qoder-shaped and for the Gemini-shaped agent as two tests, so that a
/// failure in one shape never hides the other.
macro_rules! each_shape {
    ($($case:ident),+ $(,)?) => {
        mod qoder {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(super::Shape::Qoder).await;
                }
            )+
        }
        mod gemini {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(super::Shape::Gemini).await;
                }
            )+
        }
    };
}

each_shape!(
    each_shape_opens_a_session_and_an_agent_version_other_than_the_binding_ends_the_agent,
    an_approval_over_a_megabyte_is_answered_cancelled_and_the_turn_is_cancelled,
    a_repeated_id_0_or_an_id_with_a_leading_zero_ends_the_agent,
    an_oversized_update_is_skipped_and_the_next_update_still_arrives,
    an_oversized_line_of_any_other_kind_ends_the_agent,
    kr_req_12_27_a_file_or_terminal_request_is_answered_method_not_found_and_reaches_no_consumer,
    a_line_that_is_not_json_and_a_message_for_another_session_are_not_taken,
    a_text_that_starts_a_command_of_the_agent_never_reaches_it,
    an_approval_the_person_accepts_is_answered_with_the_option_that_allows_it_once,
);
