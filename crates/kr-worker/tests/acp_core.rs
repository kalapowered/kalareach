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
use kr_worker::acp::core::{Config, Core, Event, HANDSHAKE_DEADLINE, MAX_APPROVAL_BYTES, Refusal};
use kr_worker::acp::frame::{Line, LineReader, MAX_LINE_BYTES};
use kr_worker::acp::text::{MAX_PROMPT_BYTES, TextRefusal};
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

    fn oversized(&mut self, prefix: &[u8]) {
        self.core.oversized(prefix, self.clock.now());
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

    /// A notification of a kind the client does not know: it is dropped with a notice.
    fn unknown_notification(&mut self) {
        self.feed(&json!({"jsonrpc": "2.0", "method": "x/unknown"}));
    }
}

fn notices(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Notice(_)))
        .count()
}

fn start(dialect: AcpDialect, expected_version: &str) -> Harness {
    start_with(member(dialect), expected_version)
}

fn start_with(member: AcpMember, expected_version: &str) -> Harness {
    let clock = ManualClock::new();
    let core = Core::new(
        Config {
            cwd: "/work".to_owned(),
            member,
            expected_version: expected_version.to_owned(),
        },
        clock.now(),
    );
    Harness { core, clock }
}

/// A core whose handshake is done, with the frames and events of the handshake taken.
fn open(dialect: AcpDialect) -> Harness {
    open_with(member(dialect))
}

fn open_with(member: AcpMember) -> Harness {
    let mut agent = start_with(member, "1.1.63");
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
    let mut agent = start(AcpDialect::Qoder, "1.1.63");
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
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": 1, "agentInfo": {"version": "1.1.63"}}}));
    assert_eq!(
        agent.frames(),
        [json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
            "params": {"cwd": "/work", "mcpServers": []}})]
    );
}

#[test]
fn a_protocol_version_or_an_agent_version_that_does_not_match_ends_the_agent() {
    let mut agent = start(AcpDialect::Gemini, "1.1.63");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 2}}));
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("protocol version"))
    );
    let mut agent = start(AcpDialect::Gemini, "0.60.0");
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
    let mut agent = start(AcpDialect::Qoder, "1.1.63");
    agent
        .clock
        .advance(HANDSHAKE_DEADLINE - Duration::from_secs(1));
    agent.core.expire(agent.clock.now());
    assert_eq!(agent.ended(), None, "29 seconds is within the deadline");
    agent.clock.advance(Duration::from_secs(1));
    agent.core.expire(agent.clock.now());
    assert!(agent.ended().is_some_and(|why| why.contains("sign-in")));

    let mut agent = start(AcpDialect::Qoder, "1.1.63");
    agent.clock.advance(Duration::from_secs(20));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": 1, "agentInfo": {"version": "1.1.63"}}}));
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
    let events = agent.events();
    assert!(
        matches!(events.as_slice(), [Event::Notice(_)]),
        "the update is dropped with a notice, not {events:?}"
    );
    agent.clock.advance(Duration::from_secs(1));
    let mut wrong = permission_params("read", &once_and_cancel());
    wrong["sessionId"] = json!("other");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 0, "method": "session/request_permission", "params": wrong}));
    let events = agent.events();
    assert!(
        matches!(events.as_slice(), [Event::Notice(_)]),
        "the request is refused with a notice, not {events:?}"
    );
    assert_eq!(agent.frames()[0]["error"]["code"], -32602);
    agent.feed(&json!({"jsonrpc": "2.0", "method": "session/update",
        "params": {"sessionId": SESSION, "update": {"sessionUpdate": "agent_message_chunk"}}}));
    assert!(matches!(agent.events().as_slice(), [Event::Update(_)]));
}

#[test]
fn an_answer_is_proceed_once_or_cancel_and_never_a_duplicate_a_persistent_a_mode_or_another_id() {
    let member = member(AcpDialect::Qoder);
    let offered = |options: &[(&str, &str)]| {
        Permission::parse(&permission_params("read", options), &member).expect("a request")
    };
    let twice = offered(&[
        ("proceed_once", "allow_once"),
        ("proceed_once", "allow_once"),
    ]);
    assert_eq!(twice.answer(Decision::Accept), Err(Refused::DeclineOnly));
    let persistent_only = offered(&[
        ("proceed_always", "allow_always"),
        ("cancel", "reject_once"),
    ]);
    assert_eq!(
        persistent_only.answer(Decision::Accept),
        Err(Refused::DeclineOnly)
    );
    let persistent_kinds = offered(&[
        ("proceed_once", "allow_always"),
        ("cancel", "reject_always"),
    ]);
    assert!(!persistent_kinds.can_accept());
    assert_eq!(
        persistent_kinds.answer(Decision::Accept),
        Err(Refused::DeclineOnly)
    );
    assert_eq!(
        persistent_kinds.answer(Decision::Decline),
        Ok(Answer::Cancelled),
        "an id under a kind that outlasts the call is not selected"
    );
    let other_id = offered(&[("run", "allow_once"), ("cancel", "reject_once")]);
    assert!(!other_id.can_accept());
    assert_eq!(
        other_id.answer(Decision::Accept),
        Err(Refused::DeclineOnly),
        "an allow-once option of another id is no accept"
    );
    let request = offered(&once_and_cancel());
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
    assert_eq!(
        think.answer(Decision::Decline),
        Ok(Answer::Selected("cancel".to_owned())),
        "a decline of the request is still sent"
    );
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
    agent.oversized(&approval_prefix("0"));
    let frames = agent.frames();
    assert_eq!(frames[0]["id"], 0);
    assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(frames[1]["method"], "session/cancel");
    assert_eq!(agent.ended(), None);
    agent.oversized(&approval_prefix("1"));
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
        agent.oversized(&approval_prefix("0"));
        agent.frames();
        agent.oversized(&approval_prefix(id));
        (agent.ended(), agent.frames())
    };
    assert_eq!(
        repeated("0"),
        (Some(ENDED_OVERSIZE), vec![]),
        "a repeated 0"
    );
    let mut agent = open(AcpDialect::Qoder);
    agent.oversized(&approval_prefix("07"));
    assert_eq!(agent.ended(), Some(ENDED_OVERSIZE), "a leading zero");
    let mut agent = open(AcpDialect::Qoder);
    agent.oversized(&approval_prefix("1234567890123456"));
    assert_eq!(agent.ended(), Some(ENDED_OVERSIZE), "sixteen digits");
    let mut agent = open(AcpDialect::Qoder);
    agent.feed(&json!({"jsonrpc": "2.0", "id": 5, "method": "x/unknown"}));
    agent.frames();
    agent.oversized(&approval_prefix("3"));
    assert_eq!(
        agent.ended(),
        Some(ENDED_OVERSIZE),
        "an id not above the largest seen"
    );
}

#[test]
fn an_oversized_update_is_skipped_and_every_other_oversized_line_ends_the_agent() {
    let mut agent = open(AcpDialect::Gemini);
    agent.oversized(br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"#);
    assert_eq!(agent.ended(), None, "an oversized update is skipped");
    for prefix in [
        &br#"{"jsonrpc":"2.0","id":5,"method":"x/other","params":{"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"#[..],
        &br#"{"id":0,"jsonrpc":"2.0","method":"session/request_permission","#[..],
        &b"not json at all"[..],
    ] {
        let mut agent = open(AcpDialect::Gemini);
        agent.oversized(prefix);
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

/// A permission request of this session under `id`, padded to exactly `bytes` bytes.
fn approval_of(id: u64, bytes: usize) -> Vec<u8> {
    let request = |padding: &str| {
        json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {
            "sessionId": SESSION,
            "toolCall": {"toolCallId": "c1", "kind": "read"},
            "options": [
                {"optionId": "proceed_once", "name": "Allow", "kind": "allow_once"},
                {"optionId": "cancel", "name": "Reject", "kind": "reject_once"},
            ],
            "padding": padding,
        }})
        .to_string()
    };
    let bare = request("").len();
    let line = request(&"x".repeat(bytes - bare));
    assert_eq!(line.len(), bytes);
    line.into_bytes()
}

#[test]
fn an_approval_over_512_kib_is_answered_cancelled_with_a_notice_and_one_at_the_bound_is_shown() {
    let mut agent = open(AcpDialect::Gemini);
    agent
        .core
        .receive(&approval_of(3, MAX_APPROVAL_BYTES), agent.clock.now());
    assert!(
        matches!(agent.events().as_slice(), [Event::Approval { .. }]),
        "an approval of 512 KiB is shown"
    );
    assert!(agent.frames().is_empty(), "and waits for the person");
    for (id, bytes) in [(4, MAX_APPROVAL_BYTES + 1), (5, MAX_LINE_BYTES)] {
        agent.clock.advance(Duration::from_secs(1));
        agent
            .core
            .receive(&approval_of(id, bytes), agent.clock.now());
        let events = agent.events();
        assert!(
            matches!(events.as_slice(), [Event::Notice(_)]),
            "{bytes} bytes: a notice and nothing the person could answer, not {events:?}"
        );
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "{bytes} bytes");
        assert_eq!(frames[0]["id"], id);
        assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    }
}

#[test]
fn a_text_over_64_kib_is_refused_by_both_methods_and_one_at_the_bound_is_sent() {
    let mut agent = open(AcpDialect::Qoder);
    let over = "a".repeat(MAX_PROMPT_BYTES + 1);
    // The bound counts bytes: this text has half as many characters as the bound.
    let wide = "\u{e9}".repeat(MAX_PROMPT_BYTES / 2 + 1);
    for text in [&over, &wide] {
        assert_eq!(
            agent.core.queue(text),
            Err(Refusal::Text(TextRefusal::TooLong))
        );
        assert_eq!(
            agent.core.submit(text),
            Err(Refusal::Text(TextRefusal::TooLong))
        );
    }
    assert!(
        agent.frames().is_empty(),
        "no refused text reaches the agent"
    );
    let at_the_bound = "a".repeat(MAX_PROMPT_BYTES);
    assert_eq!(agent.core.queue(&at_the_bound), Ok(()));
    assert!(agent.core.submit(&at_the_bound).is_ok());
    assert_eq!(agent.frames()[0]["method"], "session/prompt");
}

#[test]
fn a_notice_is_shown_once_a_second() {
    let mut agent = open(AcpDialect::Gemini);
    for _ in 0..5 {
        agent.unknown_notification();
    }
    assert_eq!(notices(&agent.events()), 1, "five in one instant show one");
    agent.clock.advance(Duration::from_millis(999));
    agent.unknown_notification();
    assert_eq!(notices(&agent.events()), 0, "999 ms is within the second");
    agent.clock.advance(Duration::from_millis(1));
    agent.unknown_notification();
    assert_eq!(notices(&agent.events()), 1, "a second later one is shown");
    agent.clock.advance(Duration::from_secs(1));
    agent.oversized(br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"#);
    assert_eq!(
        notices(&agent.events()),
        1,
        "an oversized line reads the clock too"
    );
}

#[test]
fn twenty_notices_are_shown_in_a_turn_and_the_rest_are_counted_when_it_ends() {
    let mut agent = open(AcpDialect::Qoder);
    let prompt = agent.core.submit("go").expect("a prompt");
    for _ in 0..25 {
        agent.clock.advance(Duration::from_secs(1));
        agent.unknown_notification();
    }
    let events = agent.events();
    assert_eq!(notices(&events), 20, "twenty are shown");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Event::NoticesSkipped(_))),
        "the count of the rest waits for the end of the turn"
    );
    agent.feed(&json!({"jsonrpc": "2.0", "id": prompt, "result": {"stopReason": "end_turn"}}));
    assert!(
        matches!(
            agent.events().as_slice(),
            [Event::NoticesSkipped(5), Event::PromptReply { .. }]
        ),
        "the five that were not shown are counted before the turn's end"
    );
    agent.core.submit("again").expect("a prompt");
    agent.clock.advance(Duration::from_secs(1));
    agent.unknown_notification();
    assert!(
        matches!(agent.events().as_slice(), [Event::Notice(_)]),
        "the next turn has its own twenty, and the five are not counted twice"
    );
}

#[test]
fn the_count_of_notices_that_were_not_shown_comes_before_the_end_of_the_agent() {
    let mut agent = open(AcpDialect::Gemini);
    for _ in 0..22 {
        agent.unknown_notification();
    }
    agent.core.agent_output_ended();
    assert!(
        matches!(
            agent.events().as_slice(),
            [Event::Notice(_), Event::NoticesSkipped(21), Event::Ended(_)]
        ),
        "one shown, 21 counted, then the end"
    );
}

#[test]
fn notices_between_turns_are_counted_when_the_next_turn_starts() {
    let mut agent = open(AcpDialect::Qoder);
    for _ in 0..5 {
        agent.unknown_notification();
    }
    agent.core.submit("go").expect("a prompt");
    assert!(
        matches!(
            agent.events().as_slice(),
            [Event::Notice(_), Event::NoticesSkipped(4)]
        ),
        "one shown, four counted, before the turn starts"
    );
}

fn offered(kind: &str, options: &[(&str, &str)]) -> Permission {
    Permission::parse(
        &permission_params(kind, options),
        &member(AcpDialect::Qoder),
    )
    .expect("a request")
}

fn with_a_mode() -> Vec<(&'static str, &'static str)> {
    vec![
        ("proceed_once", "allow_once"),
        ("plan", "allow_once"),
        ("cancel", "reject_once"),
    ]
}

#[test]
fn a_decline_of_a_request_that_offers_a_mode_is_the_outcome_cancelled_even_with_cancel_offered() {
    let with_mode = offered("read", &with_a_mode());
    assert_eq!(with_mode.answer(Decision::Decline), Ok(Answer::Cancelled));
    assert_eq!(
        with_mode.answer(Decision::Accept),
        Err(Refused::DeclineOnly)
    );
    let mut agent = open(AcpDialect::Qoder);
    agent
        .core
        .decide(4, &with_mode, Decision::Decline)
        .expect("a decline");
    let frames = agent.frames();
    assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
}

#[test]
fn a_request_that_offers_neither_proceed_once_nor_cancel_is_answered_cancelled_with_a_notice() {
    let mut agent = open(AcpDialect::Qoder);
    let none: [&[(&str, &str)]; 3] = [
        &[],
        &[("proceed_always", "allow_always")],
        &[("plan", "allow_once"), ("yolo", "allow_once")],
    ];
    for (number, options) in none.iter().enumerate() {
        agent.clock.advance(Duration::from_secs(1));
        let id = number + 3;
        agent.feed(
            &json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": permission_params("read", options)}),
        );
        let events = agent.events();
        assert!(
            matches!(events.as_slice(), [Event::Notice(_)]),
            "{options:?}: a notice and nothing to answer, not {events:?}"
        );
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "{options:?}");
        assert_eq!(frames[0]["id"], id);
        assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    }
}

#[test]
fn a_request_that_can_only_be_declined_is_shown_with_a_notice() {
    let mut agent = open(AcpDialect::Gemini);
    let only_decline: [(&str, Vec<(&str, &str)>); 3] = [
        ("think", once_and_cancel()),
        (
            "read",
            vec![
                ("proceed_once", "allow_once"),
                ("proceed_once", "allow_once"),
                ("cancel", "reject_once"),
            ],
        ),
        ("read", with_a_mode()),
    ];
    for (number, (kind, options)) in only_decline.iter().enumerate() {
        agent.clock.advance(Duration::from_secs(1));
        agent.feed(&json!({"jsonrpc": "2.0", "id": number + 3,
            "method": "session/request_permission",
            "params": permission_params(kind, options)}));
        let events = agent.events();
        assert_eq!(notices(&events), 1, "{kind} {options:?}: {events:?}");
        assert!(
            events.iter().any(
                |event| matches!(event, Event::Approval { request, .. } if !request.can_accept())
            ),
            "{kind} {options:?}: the person can still decline"
        );
        assert!(agent.frames().is_empty(), "and the agent waits for that");
    }
}

#[test]
fn a_response_that_has_not_exactly_one_of_result_and_error_does_not_end_a_turn() {
    let mut agent = open(AcpDialect::Qoder);
    let prompt = agent.core.submit("go").expect("a prompt");
    agent.frames();
    let replied = |events: &[Event]| {
        events
            .iter()
            .any(|event| matches!(event, Event::PromptReply { .. }))
    };
    for reply in [
        json!({"jsonrpc": "2.0", "id": prompt}),
        json!({"jsonrpc": "2.0", "id": prompt, "result": {"stopReason": "end_turn"},
            "error": {"code": -1, "message": "both"}}),
        json!({"jsonrpc": "2.0", "id": prompt, "method": 7,
            "result": {"stopReason": "end_turn"}}),
    ] {
        agent.feed(&reply);
        assert!(!replied(&agent.events()), "{reply}");
    }
    agent.feed(&json!({"jsonrpc": "2.0", "id": prompt, "result": {"stopReason": "end_turn"}}));
    assert!(
        replied(&agent.events()),
        "a whole reply still ends the turn"
    );
}

#[test]
fn a_request_under_an_id_that_is_not_an_integer_is_dropped() {
    let mut agent = open(AcpDialect::Qoder);
    let ids = [
        json!({"a": 1}),
        json!([1]),
        json!(true),
        json!(1.5),
        json!(-1),
        json!("7"),
        json!(null),
    ];
    for id in &ids {
        agent.feed(
            &json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": permission_params("read", &once_and_cancel())}),
        );
        assert!(
            agent.frames().is_empty(),
            "{id}: nothing is answered under an id the client does not write"
        );
        assert!(
            agent
                .events()
                .iter()
                .all(|event| !matches!(event, Event::Approval { .. })),
            "{id}: no approval is shown"
        );
    }
    agent.feed(
        &json!({"jsonrpc": "2.0", "id": 9, "method": "session/request_permission",
        "params": permission_params("read", &once_and_cancel())}),
    );
    assert!(
        agent
            .events()
            .iter()
            .any(|event| matches!(event, Event::Approval { .. })),
        "an integer id is taken"
    );
}

#[test]
fn a_frame_with_neither_method_nor_id_counts_as_a_line_that_is_not_json_rpc() {
    let mut agent = open(AcpDialect::Gemini);
    for _ in 0..19 {
        agent
            .core
            .receive(br#"{"jsonrpc":"2.0"}"#, agent.clock.now());
    }
    assert_eq!(agent.ended(), None);
    agent
        .core
        .receive(br#"{"jsonrpc":"2.0"}"#, agent.clock.now());
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("not JSON-RPC"))
    );
}

/// A reply to the prompt `id`, padded to exactly `bytes` bytes.
fn reply_of(id: u64, bytes: usize) -> Vec<u8> {
    let reply = |padding: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"stopReason":"end_turn"}},"padding":"{padding}"}}"#
        )
    };
    let line = reply(&"x".repeat(bytes - reply("").len()));
    assert_eq!(line.len(), bytes);
    line.into_bytes()
}

#[test]
fn a_line_over_the_frame_bound_given_whole_to_the_core_is_taken_by_its_form() {
    let mut agent = open(AcpDialect::Gemini);
    let prompt = agent.core.submit("go").expect("a prompt");
    agent
        .core
        .receive(&reply_of(prompt, MAX_LINE_BYTES), agent.clock.now());
    assert!(
        agent
            .events()
            .iter()
            .any(|event| matches!(event, Event::PromptReply { .. })),
        "a reply of exactly the bound is taken"
    );
    let prompt = agent.core.submit("again").expect("a prompt");
    agent
        .core
        .receive(&reply_of(prompt, MAX_LINE_BYTES + 1), agent.clock.now());
    let events = agent.events();
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Event::PromptReply { .. })),
        "a reply over the bound is no reply"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Ended(why) if *why == ENDED_OVERSIZE)),
        "{events:?}"
    );

    let mut agent = open(AcpDialect::Gemini);
    let update = format!(
        r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{SESSION}","update":{{"pad":"{}"}}}}}}"#,
        "x".repeat(MAX_LINE_BYTES)
    );
    agent.core.receive(update.as_bytes(), agent.clock.now());
    let events = agent.events();
    assert!(
        matches!(events.as_slice(), [Event::Notice(_)]),
        "an update over the bound is skipped with a notice, not {events:?}"
    );
}

#[test]
fn an_oversized_approval_under_a_fifteen_digit_id_is_answered() {
    let mut agent = open(AcpDialect::Qoder);
    agent.oversized(&approval_prefix("123456789012345"));
    let frames = agent.frames();
    assert!(!frames.is_empty(), "the approval is answered");
    assert_eq!(frames[0]["id"], 123_456_789_012_345_u64);
    assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(agent.ended(), None);
}

#[test]
fn an_error_reply_to_initialize_ends_the_agent_with_a_reason_of_its_own() {
    let mut agent = start(AcpDialect::Gemini, "1.1.63");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1,
        "error": {"code": -32000, "message": "sign in first"}}));
    let why = agent.ended().expect("the agent is ended");
    assert!(why.contains("initialize"), "{why}");
    assert!(
        !why.contains("protocol version"),
        "an error is no version mismatch: {why}"
    );
}

#[test]
fn the_command_prefixes_are_refused_whatever_the_members_list_holds() {
    let mut empty = member(AcpDialect::Qoder);
    empty.text_prefixes = Vec::new();
    let mut agent = open_with(empty);
    for text in ["/rewind", "  $x"] {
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
    assert!(agent.frames().is_empty());
}

const OVERSIZED_UPDATE: &[u8] =
    br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"#;

#[test]
fn a_recognised_oversized_message_starts_the_count_of_lines_that_are_not_json_rpc_again() {
    let forms: [(&str, Vec<u8>); 2] = [
        ("an update", OVERSIZED_UPDATE.to_vec()),
        ("an approval", approval_prefix("0")),
    ];
    for (form, prefix) in forms {
        let mut agent = open(AcpDialect::Gemini);
        for _ in 0..19 {
            agent.core.receive(b"not json", agent.clock.now());
        }
        agent.oversized(&prefix);
        for _ in 0..19 {
            agent.core.receive(b"not json", agent.clock.now());
        }
        assert_eq!(
            agent.ended(),
            None,
            "{form}: nineteen lines, {form} and nineteen lines are not twenty in a row"
        );
        agent.core.receive(b"not json", agent.clock.now());
        assert!(
            agent
                .ended()
                .is_some_and(|why| why.contains("not JSON-RPC")),
            "{form}: the twentieth line after it ends the agent"
        );
    }
}

#[test]
fn a_response_whose_error_is_not_an_object_with_a_code_and_a_message_changes_nothing() {
    let mut agent = open(AcpDialect::Qoder);
    let prompt = agent.core.submit("go").expect("a prompt");
    agent.frames();
    for error in [
        json!(null),
        json!("failed"),
        json!([-1, "m"]),
        json!({}),
        json!({"code": "1", "message": "m"}),
        json!({"code": 1.5, "message": "m"}),
        json!({"code": 1}),
        json!({"message": "m"}),
        json!({"code": 1, "message": 5}),
    ] {
        agent.clock.advance(Duration::from_secs(1));
        agent.feed(&json!({"jsonrpc": "2.0", "id": prompt, "error": error}));
        let events = agent.events();
        assert!(
            matches!(events.as_slice(), [Event::Notice(_)]),
            "{error}: dropped with a notice, not {events:?}"
        );
        assert!(agent.frames().is_empty(), "{error}");
    }
    agent.feed(&json!({"jsonrpc": "2.0", "id": prompt,
        "error": {"code": -32000, "message": "refused"}}));
    assert!(
        matches!(
            agent.events().as_slice(),
            [Event::PromptReply {
                stop_reason: None,
                ..
            }]
        ),
        "a whole error still ends the turn"
    );
    let mut agent = open(AcpDialect::Qoder);
    for _ in 0..19 {
        agent.core.receive(
            br#"{"jsonrpc":"2.0","id":3,"error":null}"#,
            agent.clock.now(),
        );
    }
    assert_eq!(agent.ended(), None);
    agent.core.receive(
        br#"{"jsonrpc":"2.0","id":3,"error":null}"#,
        agent.clock.now(),
    );
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("not JSON-RPC")),
        "twenty malformed errors in a row end the agent"
    );
}

#[test]
fn a_malformed_error_during_the_handshake_does_not_end_it() {
    let mut agent = start(AcpDialect::Gemini, "1.1.63");
    agent.frames();
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "error": null}));
    assert_eq!(agent.ended(), None, "a malformed error is not an error");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": 1, "agentInfo": {"version": "1.1.63"}}}));
    assert_eq!(agent.frames().len(), 1, "the handshake goes on");
    agent.clock.advance(Duration::from_secs(1));
    agent.feed(&json!({"jsonrpc": "2.0", "id": 2, "error": {"code": 1}}));
    assert_eq!(agent.ended(), None, "nor does it end the session's opening");
    agent.feed(&json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": SESSION}}));
    assert!(
        agent
            .events()
            .iter()
            .any(|event| matches!(event, Event::Ready { .. })),
        "the session opens"
    );
}

#[test]
fn a_request_that_offers_only_one_of_the_two_answer_ids_is_still_shown() {
    let mut agent = open(AcpDialect::Qoder);
    agent.feed(
        &json!({"jsonrpc": "2.0", "id": 3, "method": "session/request_permission",
        "params": permission_params("read", &[
            ("proceed_once", "allow_once"), ("proceed_always", "allow_always")])}),
    );
    let events = agent.events();
    assert!(
        matches!(events.as_slice(), [Event::Approval { request, .. }] if request.can_accept()),
        "a request with no cancel is shown and can be accepted, not {events:?}"
    );
    assert!(agent.frames().is_empty(), "the agent waits for the person");
    agent.clock.advance(Duration::from_secs(1));
    agent.feed(
        &json!({"jsonrpc": "2.0", "id": 4, "method": "session/request_permission",
        "params": permission_params("read", &[("cancel", "reject_once")])}),
    );
    let events = agent.events();
    assert_eq!(notices(&events), 1, "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Approval { request, .. } if !request.can_accept())),
        "a request with only cancel is shown and can be declined: {events:?}"
    );
    assert!(agent.frames().is_empty(), "the agent waits for the person");
}

#[test]
fn a_frame_that_is_not_marked_json_rpc_2_0_changes_nothing_and_counts_toward_the_twenty() {
    let mut agent = open(AcpDialect::Qoder);
    let prompt = agent.core.submit("go").expect("a prompt");
    agent.frames();
    for marker in [Some(json!("1.0")), Some(json!(2.0)), None] {
        let marked = |mut frame: Value| {
            if let Some(marker) = &marker {
                frame["jsonrpc"] = marker.clone();
            }
            frame
        };
        agent.clock.advance(Duration::from_secs(1));
        agent.feed(&marked(
            json!({"id": prompt, "result": {"stopReason": "end_turn"}}),
        ));
        agent.feed(&marked(
            json!({"id": 9, "method": "session/request_permission",
            "params": permission_params("read", &once_and_cancel())}),
        ));
        agent.feed(&marked(json!({"method": "session/update", "params": {
            "sessionId": SESSION, "update": {"sessionUpdate": "agent_message_chunk"}}})));
        let events = agent.events();
        assert!(
            events.iter().all(|event| matches!(event, Event::Notice(_))),
            "{marker:?}: nothing but a notice, not {events:?}"
        );
        assert!(agent.frames().is_empty(), "{marker:?}");
    }
    let mut agent = open(AcpDialect::Qoder);
    for _ in 0..19 {
        agent
            .core
            .receive(br#"{"id":1,"result":{}}"#, agent.clock.now());
    }
    assert_eq!(agent.ended(), None);
    agent
        .core
        .receive(br#"{"id":1,"result":{}}"#, agent.clock.now());
    assert!(
        agent
            .ended()
            .is_some_and(|why| why.contains("not JSON-RPC")),
        "twenty frames with no marker in a row end the agent"
    );
}

#[test]
fn a_prefix_the_members_list_adds_is_refused_together_with_the_two_the_core_always_refuses() {
    let mut listed = member(AcpDialect::Qoder);
    listed.text_prefixes = vec!["!".to_owned()];
    let mut agent = open_with(listed);
    for text in ["!x", "  !x", "/x"] {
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
    assert!(agent.frames().is_empty());
    assert!(agent.core.submit("hello").is_ok(), "other text is sent");
}

#[test]
fn an_option_id_that_is_offered_twice_under_any_kinds_is_never_selected() {
    let twice_allowed = offered(
        "read",
        &[
            ("proceed_once", "allow_once"),
            ("proceed_once", "allow_always"),
            ("cancel", "reject_once"),
        ],
    );
    assert!(
        !twice_allowed.can_accept(),
        "an accept would name an id that is offered twice"
    );
    assert_eq!(
        twice_allowed.answer(Decision::Accept),
        Err(Refused::DeclineOnly)
    );
    assert_eq!(
        twice_allowed.answer(Decision::Decline),
        Ok(Answer::Selected("cancel".to_owned()))
    );
    for second in ["reject_once", "reject_always", "allow_always", "other"] {
        let twice_rejected = offered(
            "read",
            &[
                ("proceed_once", "allow_once"),
                ("cancel", "reject_once"),
                ("cancel", second),
            ],
        );
        assert_eq!(
            twice_rejected.answer(Decision::Decline),
            Ok(Answer::Cancelled),
            "cancel offered twice, the second as {second}"
        );
        let mut agent = open(AcpDialect::Qoder);
        assert_eq!(
            agent.core.decide(5, &twice_rejected, Decision::Decline),
            Ok(()),
            "{second}: the decline is sent"
        );
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "{second}: the agent is not left waiting");
        assert_eq!(frames[0]["result"]["outcome"]["outcome"], "cancelled");
    }
}
