//! The wire form of `session.command.result`: which members an answer holds in each state.

use kr_protocol::ids::{CommandWaitId, SessionId};
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session_command_result::{
    CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
};

/// The members every answer carries, whatever its state.
const MEMBERS: [&str; 6] = [
    "state",
    "serial",
    "exit_status",
    "duration_ms",
    "started_at_ms",
    "ended_at_ms",
];

fn members_of(result: &SessionCommandResultResult) -> serde_json::Map<String, serde_json::Value> {
    match serde_json::to_value(result).expect("the answer encodes") {
        serde_json::Value::Object(members) => members,
        other => panic!("an answer is an object, not {other}"),
    }
}

#[test]
fn an_answer_holds_every_member_and_each_state_names_the_ones_it_fills() {
    let ended = SessionCommandResultResult {
        state: CommandResultState::Ended,
        serial: Nullable::some(U64::new(4)),
        exit_status: Nullable::some(U64::new(7)),
        duration_ms: Nullable::some(DurationMs::new(4_200)),
        started_at_ms: Nullable::some(TimestampMs::new(1_000)),
        ended_at_ms: Nullable::some(TimestampMs::new(5_200)),
    };
    let held = |result: &SessionCommandResultResult| -> Vec<&'static str> {
        let members = members_of(result);
        assert_eq!(members.len(), MEMBERS.len(), "every member is present");
        MEMBERS
            .into_iter()
            .filter(|name| !members.get(*name).expect("present").is_null())
            .collect()
    };

    assert_eq!(held(&ended), MEMBERS);
    for state in [CommandResultState::Running, CommandResultState::NoneYet] {
        assert_eq!(
            held(&SessionCommandResultResult::of(state, 4)),
            ["state", "serial"],
            "{state:?} holds the serial alone"
        );
    }
    for state in [
        CommandResultState::Gone,
        CommandResultState::Busy,
        CommandResultState::Closed,
        CommandResultState::NoIntegration,
    ] {
        assert_eq!(
            held(&SessionCommandResultResult::only(state)),
            ["state"],
            "{state:?} holds the state alone"
        );
    }

    let text = serde_json::to_string(&ended).expect("encodes");
    assert!(text.contains(r#""state":"ended""#), "{text}");
    let decoded: SessionCommandResultResult = serde_json::from_str(&text).expect("decodes");
    assert_eq!(decoded, ended);
}

#[test]
fn a_question_and_an_answer_refuse_a_member_the_contract_does_not_name() {
    let session_id = SessionId::new(Uuid::from_bytes([1; 16]));
    let wait_id = CommandWaitId::new(Uuid::from_bytes([2; 16]));
    let params = SessionCommandResultParams {
        session_id,
        wait_id,
        serial: Nullable::null(),
    };
    let text = serde_json::to_string(&params).expect("encodes");
    let decoded: SessionCommandResultParams = serde_json::from_str(&text).expect("decodes");
    assert_eq!(decoded, params);
    assert!(
        decoded.serial.as_ref().is_none(),
        "the binding question names no serial"
    );

    let with_command = text.replacen('{', r#"{"command":"ls","#, 1);
    assert!(
        serde_json::from_str::<SessionCommandResultParams>(&with_command).is_err(),
        "a question with a member of its own is refused"
    );

    let answer = serde_json::to_string(&SessionCommandResultResult::only(CommandResultState::Gone))
        .expect("encodes");
    let with_folder = answer.replacen('{', r#"{"cwd":"/","#, 1);
    assert!(
        serde_json::from_str::<SessionCommandResultResult>(&with_folder).is_err(),
        "an answer that carries a directory is refused"
    );
}
