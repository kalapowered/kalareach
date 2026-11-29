//! The ACP client core on frames written by hand: what it advertises, what it refuses, and what it
//! makes of each form of a line over the frame bound. The stand-in agents play the same rules over
//! real pipes in the stand-in crate's `acp_core` cases.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-12.27 | a request for a file or terminal operation, which the client does not offer, is answered `-32601` and surfaces no event that could run it |

use std::time::Duration;

use kr_plugin_sdk::acp::{AcpDialect, AcpMember, AcpToolKind};
use kr_transport::clock::{ContinuousClock, ManualClock};
use kr_worker::acp::approval::{Answer, Decision, Permission, Refused};
use kr_worker::acp::core::{Config, Core, Event, HANDSHAKE_DEADLINE, Refusal};
use kr_worker::acp::frame::{Line, LineReader, MAX_LINE_BYTES};
use kr_worker::acp::text::TextRefusal;
use serde_json::{Value, json};

const SESSION: &str = "session-1";
const ENDED_OVERSIZE: &str = "an oversized message that could not be read";

fn member(dialect: AcpDialect) -> AcpMember {
    AcpMember {
        protocol_version: 1,
        dialect,
        allowed_kinds: vec![AcpToolKind::Read, AcpToolKind::Edit, AcpToolKind::Execute],
        text_prefixes: vec!["/".to_owned(), "$".to_owned()],
    }
}

struct Harness {
    core: Core,
    clock: ManualClock,
}

impl Harness {
    fn feed(&mut self, frame: &Value) {
        self.core
            .receive(frame.to_string().as_bytes(), self.clock.now());
    }

    fn frames(&mut self) -> Vec<Value> {
        self.core
            .take_frames()
            .iter()
            .map(|frame| serde_json::from_slice(frame).expect("a frame is json"))
            .collect()
    }

    fn events(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.core.next_event()).collect()
    }

    fn ended(&mut self) -> Option<&'static str> {
        self.events().into_iter().find_map(|event| match event {
            Event::Ended(reason) => Some(reason),
            _ => None,
        })
    }
}

fn start(dialect: AcpDialect, expected_version: Option<&str>) -> Harness {
    let clock = ManualClock::new();
    let core = Core::new(
        Config {
            cwd: "/work".to_owned(),
            member: member(dialect),
            expected_version: expected_version.map(str::to_owned),
        },
        clock.now(),
    );
    Harness { core, clock }
}

/// A core whose handshake is done, with the frames and events of the handshake taken.
fn open(dialect: AcpDialect) -> Harness {
    let mut agent = start(dialect, Some("1.1.63"));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": 1, "agentInfo": {"name": "agent", "version": "1.1.63"}}}));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": SESSION}}));
    agent.frames();
    assert!(
        matches!(agent.events().first(), Some(Event::Ready { .. })),
        "the session is open"
    );
    agent
}

fn permission_params(kind: &str, options: &[(&str, &str)]) -> Value {
    json!({
        "sessionId": SESSION,
        "toolCall": {"toolCallId": "c1", "kind": kind},
        "options": options.iter()
            .map(|(id, kind)| json!({"optionId": id, "name": id, "kind": kind}))
            .collect::<Vec<_>>(),
    })
}

fn once_and_cancel() -> Vec<(&'static str, &'static str)> {
    vec![
        ("proceed_once", "allow_once"),
        ("proceed_always", "allow_always"),
        ("cancel", "reject_once"),
    ]
}

#[test]
fn the_handshake_advertises_exactly_the_closed_capabilities() {
    let mut agent = start(AcpDialect::Qoder, None);
    assert_eq!(
        agent.frames(),
        [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false
            }}})
        ]
    );
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}}));
    assert_eq!(
        agent.frames(),
        [json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
            "params": {"cwd": "/work", "mcpServers": []}})]
    );
}

#[test]
fn a_protocol_version_or_an_agent_version_that_does_not_match_ends_the_agent() {
    let mut agent = start(AcpDialect::Gemini, None);
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 2}}));
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("protocol version"))
    );
    let mut agent = start(AcpDialect::Gemini, Some("0.60.0"));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": 1, "agentInfo": {"version": "9.9.9"}}}));
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("version other than"))
    );
}

#[test]
fn each_step_of_the_handshake_has_thirty_seconds() {
    let mut agent = start(AcpDialect::Qoder, None);
    agent
        .clock
        .advance(HANDSHAKE_DEADLINE - Duration::from_secs(1));
    agent.core.expire(agent.clock.now());
    assert_eq!(agent.ended(), None, "29 seconds is within the deadline");
    agent.clock.advance(Duration::from_secs(1));
    agent.core.expire(agent.clock.now());
    assert!(agent.ended().is_some_and(|why| why.contains("sign-in")));

    let mut agent = start(AcpDialect::Qoder, None);
    agent.clock.advance(Duration::from_secs(20));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}}));
    agent.clock.advance(Duration::from_secs(29));
    agent.core.expire(agent.clock.now());
    assert_eq!(agent.ended(), None, "session/new has its own 30 seconds");
    agent.clock.advance(Duration::from_secs(1));
    agent.core.expire(agent.clock.now());
    assert!(agent.ended().is_some_and(|why| why.contains("session")));
}

#[test]
fn an_update_or_a_request_for_another_session_is_not_taken() {
    let mut agent = open(AcpDialect::Qoder);
    agent.feed(&json!({"jsonrpc": "2.0", "method": "session/update",
        "params": {"sessionId": "other", "update": {"sessionUpdate": "agent_message_chunk"}}}));
    assert!(
        agent
            .events()
            .iter()
            .all(|event| matches!(event, Event::Notice(_)))
    );
    let mut wrong = permission_params("read", &once_and_cancel());
    wrong["sessionId"] = json!("other");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 0, "method": "session/request_permission", "params": wrong}));
    assert!(
        agent
            .events()
            .iter()
            .all(|event| matches!(event, Event::Notice(_)))
    );
    assert_eq!(agent.frames()[0]["error"]["code"], -32602);
    agent.feed(&json!({"jsonrpc": "2.0", "method": "session/update",
        "params": {"sessionId": SESSION, "update": {"sessionUpdate": "agent_message_chunk"}}}));
    assert!(matches!(agent.events().as_slice(), [Event::Update(_)]));
}

#[test]
fn an_option_that_is_duplicate_unknown_persistent_or_a_mode_is_not_sent() {
    let member = member(AcpDialect::Qoder);
    let offered = |options: &[(&str, &str)]| {
        Permission::parse(&permission_params("read", options), &member).expect("a request")
    };
    let twice = offered(&[
        ("proceed_once", "allow_once"),
        ("proceed_once", "allow_once"),
    ]);
    assert_eq!(twice.choose("proceed_once"), Err(Refused::Duplicate));
    assert_eq!(twice.answer(Decision::Accept), Err(Refused::DeclineOnly));
    let request = offered(&once_and_cancel());
    assert_eq!(request.choose("something_else"), Err(Refused::Unknown));
    for persistent in ["proceed_always", "proceed_always_and_save"] {
        assert_eq!(request.choose(persistent), Err(Refused::Persistent));
    }
    for mode in ["default", "acceptEdits", "yolo", "plan"] {
        assert_eq!(request.choose(mode), Err(Refused::Mode));
    }
    let with_mode = offered(&[("proceed_once", "allow_once"), ("plan", "allow_once")]);
    assert_eq!(
        with_mode.answer(Decision::Accept),
        Err(Refused::DeclineOnly)
    );
    assert_eq!(with_mode.answer(Decision::Decline), Ok(Answer::Cancelled));
    assert_eq!(
        request.answer(Decision::Accept),
        Ok(Answer::Selected("proceed_once".to_owned()))
    );
    assert_eq!(
        request.answer(Decision::Decline),
        Ok(Answer::Selected("cancel".to_owned()))
    );
}

#[test]
fn a_tool_kind_outside_the_table_can_only_be_declined() {
    let member = member(AcpDialect::Gemini);
    let think = Permission::parse(&permission_params("think", &once_and_cancel()), &member)
        .expect("a request");
    assert!(!think.can_accept());
    assert_eq!(think.answer(Decision::Accept), Err(Refused::DeclineOnly));
    assert_eq!(think.tool_kind(), "think");
}

#[test]
fn a_text_that_starts_with_a_command_prefix_is_refused_by_both_methods() {
    let mut agent = open(AcpDialect::Qoder);
    for text in [
        "/rewind",
        "  /rewind",
        "\n\t$x",
        "\u{feff}/extensions install",
        "\u{200b}\u{2060}$x",
        "\u{ad}\u{3000}/x",
    ] {
        assert_eq!(
            agent.core.submit(text),
            Err(Refusal::Text(TextRefusal::AgentCommand)),
            "submit {text:?}"
        );
        assert_eq!(
            agent.core.queue(text),
            Err(Refusal::Text(TextRefusal::AgentCommand)),
            "queue {text:?}"
        );
    }
    assert!(
        Refusal::Text(TextRefusal::AgentCommand)
            .to_string()
            .contains("no agent commands")
    );
    assert!(
        agent.frames().is_empty(),
        "no refused text reaches the agent"
    );
    assert_eq!(agent.core.queue("a / in the middle"), Ok(()));
    assert!(agent.core.submit("a / in the middle").is_ok());
}

#[test]
fn a_cancel_for_a_turn_that_is_over_is_refused_as_stale() {
    for dialect in [AcpDialect::Gemini, AcpDialect::Qoder] {
        let mut agent = open(dialect);
        let first = agent.core.submit("one").expect("a prompt");
        agent.feed(&json!({"jsonrpc": "2.0", "id": first, "result": {"stopReason": "end_turn"}}));
        let second = agent.core.submit("two").expect("a prompt");
        assert_eq!(
            agent.core.cancel(Some(first)),
            Err(Refusal::Stale),
            "{dialect:?}"
        );
        agent.frames();
        assert_eq!(agent.core.cancel(Some(second)), Ok(()));
        assert_eq!(agent.frames()[0]["method"], "session/cancel");
    }
}

#[test]
fn a_cancel_with_no_prompt_running_follows_the_dialect() {
    let mut gemini = open(AcpDialect::Gemini);
    assert_eq!(gemini.core.cancel(None), Err(Refusal::NothingToCancel));
    let mut qoder = open(AcpDialect::Qoder);
    assert_eq!(qoder.core.cancel(None), Ok(()));
    assert_eq!(qoder.frames()[0]["method"], "session/cancel");
}

fn approval_prefix(id: &str) -> Vec<u8> {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"session/request_permission","params":{{"sessionId":"{SESSION}","padding":"xxxx"#
    )
    .into_bytes()
}

#[test]
fn an_oversized_approval_is_answered_cancelled_and_the_turn_is_cancelled() {
    let mut agent = open(AcpDialect::Gemini);
    agent.core.oversized(&approval_prefix("0"));
    let frames = agent.frames();
    assert_eq!(frames[0]["id"], 0);
    assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(frames[1]["method"], "session/cancel");
    assert_eq!(agent.ended(), None);
    agent.core.oversized(&approval_prefix("1"));
    assert_eq!(
        agent.ended(),
        None,
        "an id above the largest seen is accepted"
    );
}

#[test]
fn an_oversized_approval_whose_id_fails_a_check_ends_the_agent() {
    let repeated = |id: &str| {
        let mut agent = open(AcpDialect::Qoder);
        agent.core.oversized(&approval_prefix("0"));
        agent.frames();
        agent.core.oversized(&approval_prefix(id));
        (agent.ended(), agent.frames())
    };
    assert_eq!(
        repeated("0"),
        (Some(ENDED_OVERSIZE), vec![]),
        "a repeated 0"
    );
    let mut agent = open(AcpDialect::Qoder);
    agent.core.oversized(&approval_prefix("07"));
    assert_eq!(agent.ended(), Some(ENDED_OVERSIZE), "a leading zero");
    let mut agent = open(AcpDialect::Qoder);
    agent.core.oversized(&approval_prefix("1234567890123456"));
    assert_eq!(agent.ended(), Some(ENDED_OVERSIZE), "sixteen digits");
    let mut agent = open(AcpDialect::Qoder);
    agent.feed(&json!({"jsonrpc": "2.0", "id": 5, "method": "x/unknown"}));
    agent.frames();
    agent.core.oversized(&approval_prefix("3"));
    assert_eq!(
        agent.ended(),
        Some(ENDED_OVERSIZE),
        "an id not above the largest seen"
    );
}

#[test]
fn an_oversized_update_is_skipped_and_every_other_oversized_line_ends_the_agent() {
    let mut agent = open(AcpDialect::Gemini);
    agent
        .core
        .oversized(br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"#);
    assert_eq!(agent.ended(), None, "an oversized update is skipped");
    for prefix in [
        &br#"{"jsonrpc":"2.0","id":5,"method":"x/other","params":{"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"#[..],
        &br#"{"id":0,"jsonrpc":"2.0","method":"session/request_permission","#[..],
        &b"not json at all"[..],
    ] {
        let mut agent = open(AcpDialect::Gemini);
        agent.core.oversized(prefix);
        assert_eq!(
            agent.ended(),
            Some(ENDED_OVERSIZE),
            "{:?}",
            String::from_utf8_lossy(prefix)
        );
    }
}

#[test]
fn kr_req_12_27_a_file_or_terminal_request_is_answered_method_not_found_and_surfaces_nothing() {
    let mut agent = open(AcpDialect::Qoder);
    for (id, method) in [
        (7, "fs/read_text_file"),
        (8, "fs/write_text_file"),
        (9, "terminal/create"),
        (10, "x/unknown"),
    ] {
        agent.feed(&json!({"jsonrpc": "2.0", "id": id, "method": method,
            "params": {"sessionId": SESSION, "path": "/etc/hostname"}}));
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "{method}");
        assert_eq!(frames[0]["id"], id);
        assert_eq!(frames[0]["error"]["code"], -32601, "{method}");
        assert!(frames[0].get("result").is_none(), "{method} gets no result");
        assert!(
            agent
                .events()
                .iter()
                .all(|event| matches!(event, Event::Notice(_))),
            "{method} reaches no consumer"
        );
    }
}

#[test]
fn a_line_that_is_not_json_rpc_is_dropped_and_twenty_in_a_row_end_the_agent() {
    let mut agent = open(AcpDialect::Gemini);
    for _ in 0..19 {
        agent.core.receive(b"this is not json", agent.clock.now());
    }
    assert_eq!(agent.ended(), None);
    agent.feed(&json!({"jsonrpc": "2.0", "method": "session/update",
        "params": {"sessionId": SESSION, "update": {}}}));
    for _ in 0..19 {
        agent
            .core
            .receive(br#"{"jsonrpc":"1.0"}"#, agent.clock.now());
    }
    assert_eq!(
        agent.ended(),
        None,
        "a message in between starts the count again"
    );
    agent.core.receive(b"{", agent.clock.now());
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("not JSON-RPC"))
    );
}

#[tokio::test]
async fn a_line_over_the_bound_is_read_to_its_newline_and_the_next_line_is_read() {
    let mut bytes = vec![b'a'; MAX_LINE_BYTES + 10];
    bytes.extend_from_slice(b"\n{\"next\":1}\n");
    let mut exact = vec![b'b'; MAX_LINE_BYTES];
    exact.push(b'\n');
    bytes.extend_from_slice(&exact);
    let mut reader = LineReader::new(tokio::io::BufReader::new(&bytes[..]));
    assert_eq!(
        reader.next().await.expect("a read"),
        Line::Oversized(vec![b'a'; 256])
    );
    assert_eq!(
        reader.next().await.expect("a read"),
        Line::Frame(b"{\"next\":1}".to_vec())
    );
    assert!(
        matches!(reader.next().await.expect("a read"), Line::Frame(line) if line.len() == MAX_LINE_BYTES)
    );
    assert_eq!(reader.next().await.expect("a read"), Line::End);
}
