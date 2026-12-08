//! `kr agent hook`: what an agent's event becomes, and that the command never stops the agent.
//!
//! Every input here is a made-up value: an event as the agents send it, with the members that a
//! live run of each agent showed, and no real conversation text and no real identity. The cases
//! that run the command start a copy of `kr` on the internal disk against a host tree of their own,
//! with a worker that the case itself holds, and nothing outside that tree is read or written.

use kr_cli::agent_hook::{EVENTS, Entry, NEUTRAL, ending_after, signal_for};
use kr_cli::cli::HookAgent;
use kr_protocol::ids::SessionId;
use kr_protocol::scalars::Uuid;
use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState, SignalAgent};

/// The request of a permission as Claude Code sends it: it carries no identity of the call.
const REQUEST: &str = r#"{"session_id":"made-up-conversation-one","transcript_path":"/made/up/transcript.jsonl","cwd":"/made/up","hook_event_name":"PermissionRequest","permission_mode":"default","effort":{"level":"made-up"},"tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"permission_suggestions":[{"type":"addRules","destination":"session","mode":"default","directories":["/made/up"]}]}"#;

/// The event before the same call: it carries the identity of the call.
const BEFORE_TOOL: &str = r#"{"session_id":"made-up-conversation-one","transcript_path":"/made/up/transcript.jsonl","cwd":"/made/up","hook_event_name":"PreToolUse","permission_mode":"default","prompt_id":"made-up-prompt-one","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"tool_use_id":"made-up-call-one"}"#;

/// The end of the same call: the members arrive in another order, with the identity of the call and
/// a result beside them.
const ENDED: &str = r#"{"hook_event_name":"PostToolUse","tool_response":{"interrupted":false,"stdout":"made-up output"},"duration_ms":12,"tool_input":{"description":"made-up words","command":"made-up-command --flag"},"tool_name":"MadeUpTool","tool_use_id":"made-up-call-one","prompt_id":"made-up-prompt-one","session_id":"made-up-conversation-one","cwd":"/made/up"}"#;

/// The end of a call whose input changed between its request and its end.
const ENDED_CHANGED: &str = r#"{"hook_event_name":"PostToolUse","tool_input":{"description":"made-up words","command":"made-up-command --other-flag"},"tool_name":"MadeUpTool","tool_use_id":"made-up-call-one","session_id":"made-up-conversation-one"}"#;

const DENIED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionDenied","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"reason":"made-up reason"}"#;

const OTHER_CALL: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"another-made-up-command","description":"made-up words"}}"#;

const OTHER_TOOL: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"AnotherMadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

/// The same call with other words for the person.
const OTHER_WORDS: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"other made-up words"}}"#;

const OTHER_CONVERSATION: &str = r#"{"session_id":"made-up-conversation-two","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

const FAILED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PostToolUseFailure","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"error":"made-up error"}"#;

const PROMPT: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"UserPromptSubmit","prompt_id":"made-up-prompt-one","prompt":"made-up prompt text"}"#;

const STOP: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"made-up words"}"#;

const STOP_FAILED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"StopFailure","error":"made-up error"}"#;

const INTERRUPT: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Interrupt","permission_mode":"default","prompt_id":"made-up-prompt-one","reason":"made-up","source":"made-up","via":"made-up"}"#;

const SESSION_START: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"SessionStart","source":"startup","model":"made-up-model"}"#;

const SESSION_END: &str =
    r#"{"session_id":"made-up-conversation-one","hook_event_name":"SessionEnd","reason":"other"}"#;

const PERMISSION_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"permission_prompt","message":"made-up notice words"}"#;

const IDLE_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"idle_prompt","message":"made-up notice words"}"#;

const OTHER_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"made_up_kind","message":"made-up notice words"}"#;

const ELICITATION: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Elicitation","mcp_server_name":"made-up-server","message":"made-up question words","mode":"form","elicitation_id":"made-up-elicitation-one"}"#;

/// The result of the same elicitation, with another identity than the question had.
const ELICITATION_RESULT: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"ElicitationResult","mcp_server_name":"made-up-server","action":"accept","content":{"made-up-field":"made-up answer"},"elicitation_id":"made-up-elicitation-two"}"#;

const OTHER_SERVER: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Elicitation","mcp_server_name":"another-made-up-server","message":"made-up question words"}"#;

/// The request of an approval as Codex sends it: its input holds words for the person, and it
/// carries no identity of the call.
const CODEX_REQUEST: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","transcript_path":"/made/up/transcript.jsonl","cwd":"/made/up","hook_event_name":"PermissionRequest","model":"made-up-model","permission_mode":"default","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

const CODEX_BEFORE_TOOL: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","cwd":"/made/up","hook_event_name":"PreToolUse","model":"made-up-model","permission_mode":"default","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag"},"tool_use_id":"made-up-call-two"}"#;

/// The end of the same call: its input has the command and not the words for the person.
const CODEX_ENDED: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","cwd":"/made/up","hook_event_name":"PostToolUse","model":"made-up-model","permission_mode":"default","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag"},"tool_response":"made-up output","tool_use_id":"made-up-call-two"}"#;

const CODEX_PROMPT: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"UserPromptSubmit","prompt":"made-up prompt text"}"#;

const CODEX_STOP: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"Stop","last_assistant_message":"made-up words"}"#;

const CODEX_INTERRUPT: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"Interrupt","model":"made-up-model","permission_mode":"default"}"#;

const CODEX_SESSION_END: &str =
    r#"{"session_id":"made-up-thread-one","hook_event_name":"SessionEnd","reason":"other"}"#;

/// Words that appear in the inputs above and must never reach the wire.
const MADE_UP_WORDS: &[&str] = &[
    "made-up",
    "MadeUpTool",
    "another-made-up",
    "/made/up",
    "transcript",
];

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([3; 16]))
}

fn signal(agent: SignalAgent, input: &str) -> Option<AgentSignalSetParams> {
    signal_for(agent, session(), input.as_bytes())
}

fn claude(input: &str) -> Option<AgentSignalSetParams> {
    signal(SignalAgent::ClaudeCode, input)
}

fn codex(input: &str) -> Option<AgentSignalSetParams> {
    signal(SignalAgent::Codex, input)
}

fn key_of(params: &AgentSignalSetParams) -> [u8; 32] {
    *params
        .key
        .0
        .as_ref()
        .expect("the signal has a key")
        .as_bytes()
}

/// The name of the event that an input carries.
fn event_name(input: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(input).ok()?;
    value
        .get("hook_event_name")?
        .as_str()
        .map(ToOwned::to_owned)
}

/// Whether a live run of the real agent showed the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    /// The event was seen, with the members of the fixture.
    Seen,
    /// No run drove the event: its row stands on the agent's own documentation.
    NotDriven,
}

/// Every event of each agent that the table names becomes the state it means, with a key exactly
/// where the state names a wait, and an event that it does not name becomes nothing. Every row of
/// the table is named here, and the rows that no live run drove are marked.
#[test]
fn each_event_becomes_the_state_it_means() {
    use AgentSignalState::{Blocked, Clear, Done, Idle, Working};
    use Probe::{NotDriven, Seen};
    let rows: &[(SignalAgent, &str, Option<AgentSignalState>, Probe)] = &[
        (SignalAgent::ClaudeCode, REQUEST, Some(Blocked), Seen),
        (SignalAgent::ClaudeCode, DENIED, Some(Clear), NotDriven),
        (SignalAgent::ClaudeCode, ENDED, Some(Clear), Seen),
        (SignalAgent::ClaudeCode, FAILED, Some(Clear), NotDriven),
        (
            SignalAgent::ClaudeCode,
            ELICITATION,
            Some(Blocked),
            NotDriven,
        ),
        (
            SignalAgent::ClaudeCode,
            ELICITATION_RESULT,
            Some(Clear),
            NotDriven,
        ),
        (SignalAgent::ClaudeCode, PROMPT, Some(Working), Seen),
        (SignalAgent::ClaudeCode, STOP, Some(Done), Seen),
        (SignalAgent::ClaudeCode, STOP_FAILED, Some(Idle), NotDriven),
        (SignalAgent::ClaudeCode, INTERRUPT, Some(Idle), Seen),
        (SignalAgent::ClaudeCode, SESSION_END, Some(Idle), Seen),
        // A notice of any kind sends nothing, and so do the events that no row names.
        (SignalAgent::ClaudeCode, PERMISSION_NOTICE, None, Seen),
        (SignalAgent::ClaudeCode, IDLE_NOTICE, None, Seen),
        (SignalAgent::ClaudeCode, OTHER_NOTICE, None, NotDriven),
        (SignalAgent::ClaudeCode, BEFORE_TOOL, None, Seen),
        (SignalAgent::ClaudeCode, SESSION_START, None, Seen),
        (SignalAgent::Codex, CODEX_REQUEST, Some(Blocked), Seen),
        (SignalAgent::Codex, CODEX_ENDED, Some(Clear), Seen),
        (SignalAgent::Codex, CODEX_PROMPT, Some(Working), Seen),
        (SignalAgent::Codex, CODEX_STOP, Some(Done), Seen),
        (SignalAgent::Codex, CODEX_INTERRUPT, Some(Idle), Seen),
        // Codex's session end never came in a live run: its row stands on the documentation.
        (SignalAgent::Codex, CODEX_SESSION_END, Some(Idle), NotDriven),
        (SignalAgent::Codex, CODEX_BEFORE_TOOL, None, Seen),
        // An event that one agent has and the other does not name changes nothing for the other.
        (SignalAgent::Codex, STOP_FAILED, None, NotDriven),
        (SignalAgent::Codex, PERMISSION_NOTICE, None, NotDriven),
    ];
    for (agent, input, expected, probe) in rows {
        let sent = signal(*agent, input);
        assert_eq!(
            sent.as_ref().map(|sent| sent.state),
            *expected,
            "{agent:?} ({probe:?}): {input}"
        );
        if let Some(sent) = sent {
            assert!(sent.is_well_formed(), "{agent:?}: {input}");
            assert_eq!(sent.agent, *agent);
            assert_eq!(sent.session_id, session());
            // A key stands exactly where the state is a wait.
            assert_eq!(
                sent.key.0.is_some(),
                matches!(sent.state, Blocked | Clear),
                "{agent:?}: {input}"
            );
        }
    }
    // The case names every row of the table.
    for event in EVENTS {
        assert!(
            rows.iter().any(|(agent, input, ..)| *agent == event.agent
                && event_name(input).as_deref() == Some(event.name)),
            "no row of the case names {:?} {}",
            event.agent,
            event.name
        );
    }
}

/// The events that the installer hooks for an agent are the events that the command maps to a
/// state. A hooked event that the command maps to nothing runs a hook for nothing, and an event that
/// the command maps and no hook is installed for is a state the host never hears, unless the agent
/// sends no such event: Codex sends no session end, so its row for one has no hook.
#[test]
fn the_events_the_installer_hooks_are_the_events_the_command_maps_to_a_state() {
    use kr_cli::agent_hook::Effect;
    use kr_controller::agent_tools::hooked_events;
    use kr_protocol::skill::AgentTarget;

    // The rows of the command's table with no hook, each with the agent that sends no such event.
    const SENT_NOWHERE: [(SignalAgent, &str); 1] = [(SignalAgent::Codex, "SessionEnd")];

    fn differences(agent: SignalAgent, hooked: &[&str], mapped: &[&str]) -> Vec<String> {
        let mut found = Vec::new();
        for name in hooked {
            if !mapped.contains(name) {
                found.push(format!("{agent:?} {name}: hooked, and mapped to no state"));
            }
        }
        for name in mapped {
            if !hooked.contains(name) && !SENT_NOWHERE.contains(&(agent, *name)) {
                found.push(format!(
                    "{agent:?} {name}: mapped to a state, and not hooked"
                ));
            }
        }
        found
    }

    for (target, agent) in [
        (AgentTarget::ClaudeCode, SignalAgent::ClaudeCode),
        (AgentTarget::Codex, SignalAgent::Codex),
    ] {
        let hooked = hooked_events(target);
        let mapped: Vec<&str> = EVENTS
            .iter()
            .filter(|event| event.agent == agent && event.effect != Effect::Nothing)
            .map(|event| event.name)
            .collect();
        assert!(
            !hooked.is_empty() && !mapped.is_empty(),
            "{agent:?}: both tables hold rows"
        );
        assert_eq!(
            differences(agent, &hooked, &mapped),
            Vec::<String>::new(),
            "{agent:?}: the two tables differ"
        );
        // Each row that has no hook stands for a difference that is there.
        for (sender, name) in SENT_NOWHERE.iter().filter(|(sender, _)| *sender == agent) {
            assert!(
                mapped.contains(name) && !hooked.contains(name),
                "{sender:?} {name} is no difference any longer"
            );
        }
    }
    // A drift of either table is seen.
    assert_eq!(
        differences(
            SignalAgent::ClaudeCode,
            &["Stop", "MadeUpHooked"],
            &["Stop", "MadeUpMapped"]
        ),
        [
            "ClaudeCode MadeUpHooked: hooked, and mapped to no state",
            "ClaudeCode MadeUpMapped: mapped to a state, and not hooked"
        ]
    );
}

/// Input that is not an event changes nothing, whatever it is.
#[test]
fn input_that_is_not_an_event_sends_nothing() {
    for input in [
        "",
        "{",
        "[]",
        "null",
        "\"Stop\"",
        "{}",
        r#"{"hook_event_name":"Stop"}"#,
        r#"{"session_id":"made-up-conversation-one"}"#,
        r#"{"session_id":"","hook_event_name":"Stop"}"#,
        r#"{"session_id":7,"hook_event_name":"Stop"}"#,
        r#"{"session_id":"made-up-conversation-one","hook_event_name":"MadeUpEvent"}"#,
    ] {
        assert!(claude(input).is_none(), "{input}");
    }
    // A member of an unexpected type reads as absent, and the rest of the input still counts.
    let lenient = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PostToolUseFailure","tool_name":4,"tool_input":"made-up text","unknown":{"deeper":[1,2]}}"#;
    assert_eq!(
        claude(lenient).expect("a signal").state,
        AgentSignalState::Clear
    );
}

/// A wait has one key at its request and at its end, made of what both carry and of nothing else:
/// the request carries no identity of the call for either agent, so no identity stands in the key.
#[test]
fn a_request_and_the_end_of_the_same_call_give_one_key_and_two_calls_two() {
    // The fixtures hold the members of a live run: no identity at the request, one at the tool's
    // events, and words for the person at the request of Codex and not at its end.
    assert!(!REQUEST.contains("tool_use_id") && !CODEX_REQUEST.contains("tool_use_id"));
    assert!(BEFORE_TOOL.contains("tool_use_id") && ENDED.contains("tool_use_id"));
    assert!(CODEX_BEFORE_TOOL.contains("tool_use_id") && CODEX_ENDED.contains("tool_use_id"));
    assert!(CODEX_REQUEST.contains("description") && !CODEX_ENDED.contains("description"));

    let request = key_of(&claude(REQUEST).expect("a request"));
    assert_ne!(request, [0; 32]);
    // The pair has one key, however the members are ordered and whatever else the end carries.
    assert_eq!(key_of(&claude(ENDED).expect("an end")), request);
    assert_eq!(key_of(&claude(DENIED).expect("a denial")), request);
    assert_eq!(key_of(&claude(FAILED).expect("a failure")), request);
    // An identity of the call stands in no key: the same end under another identity is the same.
    let other_identity = ENDED.replace("made-up-call-one", "made-up-call-nine");
    assert_ne!(other_identity, ENDED);
    assert_eq!(key_of(&claude(&other_identity).expect("an end")), request);
    // The same holds for Codex, whose request has words for the person that its end has not.
    let asked = key_of(&codex(CODEX_REQUEST).expect("a request"));
    assert_eq!(key_of(&codex(CODEX_ENDED).expect("an end")), asked);
    assert_ne!(asked, request);
    // Two different calls have two keys.
    for other in [OTHER_CALL, OTHER_TOOL] {
        assert_ne!(
            key_of(&claude(other).expect("a request")),
            request,
            "{other}"
        );
    }
    // The same call in another conversation has the same key and another source: the host tells
    // waits apart by the pair.
    let elsewhere = claude(OTHER_CONVERSATION).expect("a request");
    assert_eq!(key_of(&elsewhere), request);
    assert_ne!(elsewhere.source, claude(REQUEST).expect("a request").source);
    // The three limits that stay. Words for the person stand in no key, so a call that differs in
    // nothing else has the same key; an identical call that did not wait has the key of one that
    // did; and a call whose input changed between its request and its end has two keys.
    assert_eq!(key_of(&claude(OTHER_WORDS).expect("a request")), request);
    assert_ne!(key_of(&claude(ENDED_CHANGED).expect("an end")), request);
    // An elicitation is told by the name of its server alone, at the question and at the result,
    // whatever identity either carries.
    let question = key_of(&claude(ELICITATION).expect("a question"));
    assert_eq!(
        key_of(&claude(ELICITATION_RESULT).expect("an answer")),
        question
    );
    assert_ne!(key_of(&claude(OTHER_SERVER).expect("a question")), question);
    assert_ne!(question, request);
}

/// The permission notice sends nothing, where the permission request of the same conversation
/// sends a wait: the notice comes after a pause, so it cannot be the start of a wait.
#[test]
fn the_permission_notice_sends_nothing() {
    assert!(claude(PERMISSION_NOTICE).is_none());
    // The control: the request of the same conversation sends a wait.
    assert_eq!(
        claude(REQUEST).expect("a request").state,
        AgentSignalState::Blocked
    );
}

/// The idle notice sends nothing: a signal that clears waits must not ride on a notice that may not
/// come while a permission dialog is open.
#[test]
fn the_idle_notice_sends_nothing() {
    assert!(claude(IDLE_NOTICE).is_none());
    assert!(claude(OTHER_NOTICE).is_none());
    // The control: the end of a turn does send.
    assert_eq!(claude(STOP).expect("a stop").state, AgentSignalState::Done);
}

/// A request holds the session, the agent, the state and two digests, and no text of the agent:
/// not in a member of the request and not in the bytes of a digest.
#[test]
fn a_request_holds_the_kind_the_state_and_digests_only() {
    let inputs = [
        REQUEST,
        ENDED,
        DENIED,
        FAILED,
        PROMPT,
        STOP,
        STOP_FAILED,
        INTERRUPT,
        SESSION_END,
        ELICITATION,
        ELICITATION_RESULT,
        CODEX_REQUEST,
        CODEX_ENDED,
        CODEX_PROMPT,
        CODEX_STOP,
        CODEX_INTERRUPT,
        CODEX_SESSION_END,
    ];
    for input in inputs {
        let agent = if input.contains("turn_id") || input == CODEX_SESSION_END {
            SignalAgent::Codex
        } else {
            SignalAgent::ClaudeCode
        };
        let sent = signal(agent, input).expect("a signal");
        let written = serde_json::to_value(&sent).expect("a request");
        let mut members: Vec<&str> = written
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(
            members,
            ["agent", "key", "session_id", "source", "state"],
            "{input}"
        );
        let mut every_byte = serde_json::to_vec(&written).expect("bytes");
        every_byte.extend_from_slice(sent.source.as_bytes());
        if let Some(key) = sent.key.0.as_ref() {
            every_byte.extend_from_slice(key.as_bytes());
        }
        for word in MADE_UP_WORDS {
            assert!(
                !every_byte
                    .windows(word.len())
                    .any(|window| window == word.as_bytes()),
                "{word} reached the wire from {input}"
            );
        }
        assert_ne!(*sent.source.as_bytes(), [0; 32], "{input}");
    }
    // The source is the conversation: one for every event of it, another for another conversation,
    // and none that the key could be taken for.
    let one = claude(REQUEST).expect("a request");
    assert_eq!(one.source, claude(STOP).expect("a stop").source);
    assert_ne!(
        one.source,
        claude(OTHER_CONVERSATION).expect("a request").source
    );
    assert_ne!(*one.source.as_bytes(), key_of(&one));
}

/// Work that panics ends the command with the same answer as work that returns: the empty object
/// and status 0.
#[test]
fn a_panic_in_the_work_gives_the_neutral_ending() {
    let outcome = std::panic::catch_unwind(|| ending_after(|| panic!("made-up fault")));
    assert!(outcome.is_ok(), "the panic left the boundary");
    let ending = outcome.unwrap_or(NEUTRAL);
    assert_eq!(ending.status, 0);
    assert_eq!(ending.text, &b"{}\n"[..]);
    let returned = ending_after(|| {});
    assert_eq!(returned.status, ending.status);
    assert_eq!(returned.text, ending.text);
}

/// Only the early entry starts the security library: a line that reached the parser found it
/// started, and a second start is refused in a test build, which leaves the call unsent.
#[test]
fn only_the_early_entry_starts_the_security_library() {
    assert!(Entry::Early.starts_the_library());
    assert!(!Entry::Parsed(HookAgent::ClaudeCode).starts_the_library());
    assert!(!Entry::Parsed(HookAgent::Codex).starts_the_library());
}

#[cfg(unix)]
mod running {
    //! The command as a program: what it prints and how it ends, against workers of every kind.

    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use kr_cli::agent_hook::{DEADLINE, INPUT_LIMIT, WRITER_GRACE};
    use kr_ipc::endpoint::{Connection, Listener};
    use kr_ipc::framed::split;
    use kr_ipc::install::Program;
    use kr_ipc::testing::TempHost;
    use kr_ipc::testing::started_environment::StartedEnvironment;
    use kr_ipc::verify::WorkerIdentity;
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::frame::StreamKind;
    use kr_protocol::hello::{ActionWindow, PROTOCOL_VERSION, ReceiveLimits};
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::{
        ActionWindowId, BootEpoch, ConnectionId, ControllerGeneration, SessionEpoch, SessionId,
    };
    use kr_protocol::local::{LocalBuild, LocalHelloAck, LocalPeer, LocalRole};
    use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64};
    use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
    use kr_protocol::update::ReleaseName;
    use kr_protocol::worker::WorkerDescriptor;
    use kr_worker::pty::ShellCommand;
    use kr_worker::runtime::SessionRuntime;
    use kr_worker::service::{ServiceBinding, WorkerService};
    use kr_worker::session::{Session, SessionConfig};

    use kr_protocol::signal::{AgentSignalSetParams, SignalAgent};

    use super::{REQUEST, signal_for};

    /// How long a run may take in these cases: far over the command's own deadline.
    const OWN_LIMIT: Duration = Duration::from_secs(3);

    /// A time that a run which does not wait for its deadline stays well under: the deadline is
    /// half a second, and a start of the command takes a few tens of milliseconds.
    const QUICK: Duration = Duration::from_millis(450);

    /// A time that a run which reads no input stays under: the command waits 400 ms for an input.
    const BEFORE_THE_INPUT_BOUND: Duration = Duration::from_millis(300);

    /// Copies the command under test to the internal disk, once.
    fn binary() -> &'static Path {
        static COPY: OnceLock<PathBuf> = OnceLock::new();
        COPY.get_or_init(|| {
            let directory =
                std::env::temp_dir().join(format!("kr-agent-hook-{}", kr_ipc::new_uuid()));
            std::fs::create_dir_all(&directory).expect("a directory on the internal disk");
            let destination = directory.join("kr");
            kr_ipc::testing::place_program(Path::new(env!("CARGO_BIN_EXE_kr")), &destination);
            destination
        })
    }

    /// What the command does with its standard input.
    enum Input {
        /// The agent writes these bytes and closes its end.
        Whole(Vec<u8>),
        /// The agent writes these bytes after this long, and closes its end.
        Late(Vec<u8>, Duration),
        /// The agent writes nothing and keeps its end open.
        Held,
    }

    /// Where the command's standard output goes.
    enum Output {
        /// To a pipe that the case reads.
        Read,
        /// To a pipe whose reading end is closed.
        Closed,
        /// To a pipe that is full and that nobody reads.
        Full,
    }

    /// How a run ended.
    struct Ran {
        /// Whether the command ended within the case's own limit.
        finished: bool,
        printed: String,
        /// What the command wrote to its error stream.
        errors: String,
        status: Option<i32>,
        took: Duration,
    }

    impl Ran {
        /// The command ended in time with status 0 and wrote nothing to its error stream.
        fn calm(&self) -> bool {
            self.finished && self.status == Some(0) && self.errors.is_empty()
        }

        /// The command ended calmly and printed an empty object.
        fn quiet(&self) -> bool {
            self.calm() && self.printed == "{}\n"
        }
    }

    /// One run of the command under test, and how it is set up.
    struct Run<'a> {
        session: Option<String>,
        attachment: Option<String>,
        arguments: Vec<&'static str>,
        input: Input,
        output: Output,
        program: Option<PathBuf>,
        polled_every: Duration,
        /// Variables of the command's environment, besides the ones every run has.
        variables: Vec<(&'static str, &'static str)>,
        // Declared last: the host tree is removed after every field that holds a file in it.
        temp: &'a TempHost,
    }

    impl<'a> Run<'a> {
        /// A run of `kr agent hook claude-code` in the host tree `temp`, with no session variable.
        fn of(temp: &'a TempHost, input: Input) -> Self {
            Self {
                session: None,
                attachment: None,
                arguments: vec!["agent", "hook", "claude-code"],
                input,
                output: Output::Read,
                program: None,
                polled_every: Duration::from_millis(10),
                variables: Vec::new(),
                temp,
            }
        }

        fn with_variable(mut self, name: &'static str, value: &'static str) -> Self {
            self.variables.push((name, value));
            self
        }

        fn in_session(mut self, session: &str) -> Self {
            self.session = Some(session.to_owned());
            self
        }

        fn with_attachment(mut self, attachment: &str) -> Self {
            self.attachment = Some(attachment.to_owned());
            self
        }

        fn with_arguments(mut self, arguments: &[&'static str]) -> Self {
            self.arguments = arguments.to_vec();
            self
        }

        fn writing_to(mut self, output: Output) -> Self {
            self.output = output;
            self
        }

        fn with_program(mut self, program: &Path) -> Self {
            self.program = Some(program.to_path_buf());
            self
        }

        fn polled_every(mut self, every: Duration) -> Self {
            self.polled_every = every;
            self
        }

        /// Starts the command, waits for its end and not past the case's own limit, and ends the
        /// command through its own handle when it is still running then.
        async fn go(self) -> Ran {
            let mut command = Command::new(self.program.as_deref().unwrap_or_else(|| binary()));
            StartedEnvironment::within(self.temp.root()).apply(&mut command);
            command
                .args(&self.arguments)
                .env("KR_RUNTIME_DIR", self.temp.paths().runtime_root())
                .env("KR_STATE_DIR", self.temp.paths().state_root())
                .stdin(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(session) = &self.session {
                command.env("KR_SESSION", session);
            }
            if let Some(attachment) = &self.attachment {
                command.env("KR_ATTACHMENT", attachment);
            }
            for (name, value) in &self.variables {
                command.env(name, value);
            }
            // The case's own end of a pipe that the output goes to, held until the run is over.
            let mut held_end = None;
            match self.output {
                Output::Read => {
                    command.stdout(Stdio::piped());
                }
                Output::Closed => {
                    let (reader, writer) = std::io::pipe().expect("a pipe");
                    drop(reader);
                    command.stdout(Stdio::from(writer));
                }
                Output::Full => {
                    let (reader, writer) = std::io::pipe().expect("a pipe");
                    fill(&writer).await;
                    command.stdout(Stdio::from(writer));
                    held_end = Some(reader);
                }
            }
            let started = Instant::now();
            let mut child = command.spawn().expect("the command starts");
            let mut agents_end = child.stdin.take().expect("a pipe");
            // The write is on a thread of its own: the command stops reading at its size bound,
            // and a write that is larger than that must not hold the case.
            let held = match self.input {
                Input::Whole(bytes) => {
                    std::thread::spawn(move || {
                        let _ = agents_end.write_all(&bytes);
                    });
                    None
                }
                Input::Late(bytes, after) => {
                    std::thread::spawn(move || {
                        std::thread::sleep(after);
                        let _ = agents_end.write_all(&bytes);
                    });
                    None
                }
                Input::Held => Some(agents_end),
            };
            let mut ended = None;
            while started.elapsed() < OWN_LIMIT {
                if let Some(status) = child.try_wait().expect("the command can be asked") {
                    ended = Some(status);
                    break;
                }
                tokio::time::sleep(self.polled_every).await;
            }
            let took = started.elapsed();
            drop(held);
            let Some(status) = ended else {
                // The command is ended through the handle that started it, and the case waits for
                // that end only as long as its bound.
                let _ = child.kill();
                let reaped = ended_within(&mut child, CLEANUP_BOUND).is_some();
                drop(held_end);
                assert!(
                    reaped,
                    "the command did not end within {CLEANUP_BOUND:?} after the case ended it"
                );
                return Ran {
                    finished: false,
                    printed: String::new(),
                    errors: String::new(),
                    status: None,
                    took,
                };
            };
            let printed = child
                .stdout
                .take()
                .map(|output| drained(output, "printed"))
                .unwrap_or_default();
            let errors = drained(child.stderr.take().expect("a pipe"), "said");
            drop(held_end);
            Ran {
                finished: true,
                printed,
                errors,
                status: status.code(),
                took,
            }
        }
    }

    /// The longest the case waits for a child of its own to end after it ended it, for a helper
    /// program to run, and for the end of a pipe that its child wrote to.
    const CLEANUP_BOUND: Duration = Duration::from_secs(2);

    /// Waits for a child of the case's own to end, not past `bound`: its status, or `None` when it
    /// still runs at the bound.
    fn ended_within(
        child: &mut std::process::Child,
        bound: Duration,
    ) -> Option<std::process::ExitStatus> {
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if started.elapsed() < bound => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) | Err(_) => return None,
            }
        }
    }

    /// Reads what a child that has ended wrote to `pipe`, on a thread of its own, and not past
    /// [`CLEANUP_BOUND`]: a pipe that something else still holds open ends the case with a sentence.
    fn drained(mut pipe: impl std::io::Read + Send + 'static, what: &str) -> String {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
        let bytes = receiver.recv_timeout(CLEANUP_BOUND);
        assert!(
            bytes.is_ok(),
            "what the command {what} was not read within {CLEANUP_BOUND:?}: something holds the pipe"
        );
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    }

    /// Makes a named pipe at `path` with a helper program of the case's own, and waits for it not
    /// past [`CLEANUP_BOUND`]. It says whether the pipe was made.
    fn made_a_named_pipe(path: &Path) -> bool {
        let Ok(mut helper) = Command::new("/usr/bin/mkfifo").arg(path).spawn() else {
            return false;
        };
        let status = ended_within(&mut helper, CLEANUP_BOUND);
        if status.is_none() {
            let _ = helper.kill();
            let reaped = ended_within(&mut helper, CLEANUP_BOUND).is_some();
            panic!(
                "the helper that makes a named pipe did not end within {CLEANUP_BOUND:?} (ended by the case: {reaped})"
            );
        }
        status.is_some_and(|status| status.success())
    }

    /// Fills the pipe that `writer` is the end of: a thread of the case writes until its writes
    /// stop, which is when the pipe is full. The thread ends when the reading end is closed.
    async fn fill(writer: &std::io::PipeWriter) {
        let mut filler = writer.try_clone().expect("a second end of the pipe");
        let written = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&written);
        std::thread::spawn(move || {
            while filler.write_all(&[b'x'; 512]).is_ok() {
                counted.fetch_add(512, Ordering::SeqCst);
            }
        });
        let mut last = usize::MAX;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let now = written.load(Ordering::SeqCst);
            if now == last && now > 0 {
                return;
            }
            last = now;
        }
    }

    /// The shortest of the times that the runs took.
    fn best_of(runs: &[Ran]) -> Duration {
        runs.iter()
            .map(|ran| ran.took)
            .fold(Duration::MAX, Duration::min)
    }

    /// Three runs of the command in a session, each with the same input.
    async fn three_runs(temp: &TempHost, session: &str, input: impl Fn() -> Input) -> Vec<Ran> {
        let mut runs = Vec::new();
        for _ in 0..3 {
            runs.push(Run::of(temp, input()).in_session(session).go().await);
        }
        runs
    }

    fn request() -> Input {
        Input::Whole(REQUEST.as_bytes().to_vec())
    }

    /// What stands where a worker's descriptor says it is.
    enum Worker {
        /// No descriptor at all.
        Unpublished,
        /// A descriptor, and nothing at its endpoint.
        Gone,
        /// A listener that takes every connection and closes it at once.
        Closes,
        /// A listener that takes every connection and never answers on it.
        Silent,
        /// A listener that answers the hello and the challenge as the session's worker, takes the
        /// call that follows, and never answers the call.
        Answers,
    }

    /// One call that a stand-in worker took: the method it names, its parameters as text, and its
    /// parameters as the signal they carry where they read as one.
    #[derive(Clone)]
    struct Call {
        method: String,
        text: String,
        signal: Option<AgentSignalSetParams>,
    }

    impl Call {
        /// The call is `agent.signal.set` with exactly the signal that the command makes for
        /// `REQUEST` in `session`, and its text holds no word of the request: digests only.
        fn is_the_signal_of_the_request(&self, session: SessionId) -> bool {
            self.is_the_signal_of(session, REQUEST)
        }

        /// The call is `agent.signal.set` with exactly the signal that the command makes for
        /// `request` in `session`, and its text holds no word of the request.
        fn is_the_signal_of(&self, session: SessionId, request: &str) -> bool {
            let expected = signal_for(SignalAgent::ClaudeCode, session, request.as_bytes());
            // Words of the request: the conversation, the tool, its input and the person's words.
            let words = [
                "made-up-conversation-one",
                "MadeUpTool",
                "made-up-command",
                "made-up words",
            ];
            self.method == "agent.signal.set"
                && expected.is_some()
                && self.signal == expected
                && !words.iter().any(|word| self.text.contains(word))
        }
    }

    /// How long a stand-in worker holds a call that it does not answer: far over the command's own
    /// deadline. The held call ends sooner, with the case.
    const WITHHELD_FOR: Duration = Duration::from_secs(30);

    /// What a stand-in worker needs to answer as the worker that a descriptor names.
    #[derive(Clone)]
    struct Standing {
        identity: Arc<WorkerIdentity>,
        endpoint: String,
        environment_id: kr_protocol::ids::EnvironmentId,
        calls: Arc<Mutex<Vec<Call>>>,
    }

    /// Answers the hello and the challenge of one connection as the worker, then reads until the
    /// call arrives, records it and holds it without an answer.
    async fn answering(connection: Connection, uid: u64, gid: u64, standing: Standing) {
        let (mut reader, mut writer) = split(connection, StreamKind::Control);
        let Ok(ControlFrame::Hello(_)) = reader.read_message::<ControlFrame>().await else {
            return;
        };
        let connection_id = ConnectionId::new(kr_ipc::new_uuid());
        let acknowledgement = LocalHelloAck {
            selected_version: PROTOCOL_VERSION,
            role: LocalRole::Worker,
            connection_id,
            environment_id: standing.environment_id,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            peer: LocalPeer {
                uid: U64::new(uid),
                gid: U64::new(gid),
                pid: Nullable::null(),
            },
            action_window: ActionWindow {
                action_window_id: ActionWindowId::new("window-1").expect("a window identifier"),
                connection_id,
                boot_epoch: BootEpoch::new(1),
                issued_at_ms: TimestampMs::new(0),
                valid_for_ms: DurationMs::new(60_000),
            },
            capabilities: CanonicalSet::new(),
            max_receive: ReceiveLimits::default(),
            // A worker that states no build is one of another level, and the command sends it
            // nothing: this one states this build's level.
            build: Some(LocalBuild::this(kr_cli::build_id())),
        };
        if writer
            .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
            .await
            .is_err()
        {
            return;
        }
        while let Ok(frame) = reader.read_message::<ControlFrame>().await {
            let (method, params) = match frame {
                ControlFrame::VerifyChallenge(challenge) => {
                    let Ok(proof) = standing.identity.answer(&challenge, &standing.endpoint) else {
                        return;
                    };
                    if writer
                        .write_message(&ControlFrame::VerifyProof(proof))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                ControlFrame::Request(request) => (request.method, request.params),
                ControlFrame::Mutation(mutation) => (mutation.method, mutation.params),
                _ => continue,
            };
            if let Ok(mut calls) = standing.calls.lock() {
                calls.push(Call {
                    method: method.as_str().to_owned(),
                    text: serde_json::to_string(&params).unwrap_or_default(),
                    signal: params.to_typed::<AgentSignalSetParams>().ok(),
                });
            }
            // The call is held, with the connection open, until the case ends or the limit.
            tokio::time::sleep(WITHHELD_FOR).await;
            return;
        }
    }

    /// A worker of one kind in `temp`, and the number of connections it took.
    struct Stood {
        session: SessionId,
        taken: Arc<AtomicUsize>,
        /// The calls that a worker of the kind `Answers` took.
        calls: Arc<Mutex<Vec<Call>>>,
        // Held until the case ends, so that the listener and the connections it holds are closed
        // by the case and by nothing else.
        serving: Option<tokio::task::JoinHandle<()>>,
    }

    impl Drop for Stood {
        fn drop(&mut self) {
            if let Some(serving) = self.serving.take() {
                serving.abort();
            }
        }
    }

    fn descriptor(
        temp: &TempHost,
        display: u64,
    ) -> (
        WorkerDescriptor,
        kr_ipc::paths::Endpoint,
        Arc<WorkerIdentity>,
    ) {
        let environment = temp.environment();
        let session = SessionId::new(kr_ipc::new_uuid());
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = WorkerIdentity::generate(
            session,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key");
        let display = DisplayNumber::new(display);
        let endpoint = environment.worker_endpoint(display).expect("an endpoint");
        let descriptor = WorkerDescriptor {
            session_id: session,
            session_epoch: SessionEpoch::V1,
            environment_id: temp.environment_id(),
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: WorkerProfile::HeadlessUser,
            published_at_ms: TimestampMs::new(0),
        };
        (descriptor, endpoint, Arc::new(identity))
    }

    fn stand(temp: &TempHost, kind: &Worker) -> Stood {
        let taken = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::new()));
        if matches!(kind, Worker::Unpublished) {
            return Stood {
                session: SessionId::new(kr_ipc::new_uuid()),
                taken,
                calls,
                serving: None,
            };
        }
        let (descriptor, endpoint, identity) = descriptor(temp, 1);
        kr_ipc::descriptor::publish(&temp.environment(), &descriptor)
            .expect("publishes the descriptor");
        let session = descriptor.session_id;
        let serving = match kind {
            Worker::Unpublished | Worker::Gone => None,
            Worker::Answers => {
                let listener = Listener::bind(&endpoint).expect("binds the endpoint");
                let counted = Arc::clone(&taken);
                let standing = Standing {
                    identity,
                    endpoint: endpoint.as_text(),
                    environment_id: temp.environment_id(),
                    calls: Arc::clone(&calls),
                };
                Some(tokio::spawn(async move {
                    // The connections' tasks end with this one: a set that is dropped aborts them.
                    let mut connections = tokio::task::JoinSet::new();
                    while let Ok((connection, peer)) = listener.accept().await {
                        counted.fetch_add(1, Ordering::SeqCst);
                        connections.spawn(answering(
                            connection,
                            u64::from(peer.uid),
                            u64::from(peer.gid),
                            standing.clone(),
                        ));
                    }
                }))
            }
            Worker::Closes | Worker::Silent => {
                let listener = Listener::bind(&endpoint).expect("binds the endpoint");
                let counted = Arc::clone(&taken);
                let holds = matches!(kind, Worker::Silent);
                Some(tokio::spawn(async move {
                    let mut held = Vec::new();
                    while let Ok((connection, _)) = listener.accept().await {
                        counted.fetch_add(1, Ordering::SeqCst);
                        if holds {
                            held.push(connection);
                        }
                    }
                }))
            }
        };
        Stood {
            session,
            taken,
            calls,
            serving,
        }
    }

    /// The calls that a stand-in worker took so far.
    fn calls_taken(stood: &Stood) -> Vec<Call> {
        stood
            .calls
            .lock()
            .map(|calls| calls.clone())
            .unwrap_or_default()
    }

    /// A session's real worker, which refuses a call from a process that is not inside the session.
    struct Refusing {
        session: SessionId,
        _serving: kr_ipc::testing::Serving,
        _closing: kr_worker::testing::ClosedOnDrop,
    }

    fn refusing_worker(temp: &TempHost) -> Refusing {
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let display = DisplayNumber::new(1);
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = Arc::new(
            WorkerIdentity::generate(
                session_id,
                SessionEpoch::V1,
                boot.clone(),
                process.clone(),
                PROTOCOL_VERSION,
            )
            .expect("a session key"),
        );
        // An in-memory store, not the platform keychain.
        let store = kr_crypto::store::MemoryStore::new();
        let controller = kr_ipc::verify::ControllerIdentity::initialise(&store, environment_id)
            .expect("a controller identity");
        let config = SessionConfig {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: display,
            shell: ShellCommand {
                program: "/bin/sh".to_owned(),
                arguments: vec!["-c".to_owned(), "exec sleep 120".to_owned()],
                cwd: "/".to_owned(),
                environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
            },
            shell_mode: ShellMode::NativeCompat,
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            dimensions: Dimensions::new(80, 24),
            journal_path: Some(environment.journal_database(session_id)),
            spool_directory: Some(environment.session_spool(session_id)),
            worker_endpoint: None,
            send_queue_bytes: 1024 * 1024,
            resident_bytes: 256 * 1024,
            time: kr_worker::action::time::TimeSources::system(),
            launch_profile: kr_protocol::session::LaunchProfile::default(),
        };
        let mut session = Session::open(config).expect("opens the session");
        session.launch().expect("launches the shell");
        let runtime = Arc::new(
            SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
                .expect("starts the runtime"),
        );
        let endpoint = environment.worker_endpoint(display).expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the endpoint");
        let service = Arc::new(
            WorkerService::new(
                Arc::clone(&runtime),
                Arc::clone(&identity),
                endpoint.clone(),
                ServiceBinding {
                    environment_id,
                    boot_identity: boot.clone(),
                    controller_public_key: *controller.public_key(),
                    controller_generation: ControllerGeneration::new(1),
                    build_id: kr_cli::build_id(),
                    journal_path: Some(environment.journal_database(session_id)),
                },
            )
            .expect("a worker service"),
        );
        let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
        let descriptor = WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: WorkerProfile::HeadlessUser,
            published_at_ms: TimestampMs::new(0),
        };
        kr_ipc::descriptor::publish(&environment, &descriptor).expect("publishes the descriptor");
        Refusing {
            session: session_id,
            _serving: serving,
            _closing: kr_worker::testing::ClosedOnDrop::of(&runtime),
        }
    }

    /// A store of the case's own with one release in it, whose `kr` is a copy of the command under
    /// test. It is removed with the case.
    struct Store {
        root: PathBuf,
        manifest: PathBuf,
        program: PathBuf,
    }

    impl Store {
        fn create() -> Self {
            let root =
                std::env::temp_dir().join(format!("kr-agent-hook-store-{}", kr_ipc::new_uuid()));
            let store = kr_ipc::install::Store::at(root.join("host"));
            store.create_directories().expect("the store's directories");
            std::fs::write(store.record(), b"{}\n").expect("the store's record");
            let release = ReleaseName::new("0.1.0+aaaaaaaaaaaa").expect("a release name");
            let directory = store.release_directory(&release);
            std::fs::create_dir_all(directory.join("bin")).expect("the release's bin");
            std::fs::write(store.manifest(&release), manifest(&release)).expect("the manifest");
            let program = directory.join("bin").join(Program::Kr.file_name());
            kr_ipc::testing::place_program(Path::new(env!("CARGO_BIN_EXE_kr")), &program);
            Self {
                root,
                manifest: store.manifest(&release),
                program,
            }
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The manifest of a release, as a store keeps it.
    fn manifest(release: &ReleaseName) -> String {
        serde_json::json!({
            "signed": {
                "_type": "kalareach-release",
                "release": release,
                "sequence": "1",
                "commit": "4254aa6e62e585478ff8dcff5518f23c7263f4ce",
                "target": "aarch64-apple-darwin",
                "os_floor": { "system": "macos", "version": "14.0" },
                "protocol_version": { "major": 0, "minor": 48, "patch": 0 },
                "public_majors": [1],
                "retained_levels": ["0.48"],
                "shells": [],
                "agents": [],
                "dependencies": { "lock_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "pinned": [], "vectors": [] },
                "stores": [{
                    "store": "registry",
                    "scope": "environment",
                    "path": "registry.sqlite",
                    "recording": { "kind": "sqlite_table", "table": "schema_version" },
                    "version": 7,
                    "migrates_from": 1,
                }],
                "files": [],
            },
            "signatures": [],
        })
        .to_string()
    }

    /// Every way the hook can fail ends the same: the empty object, status 0 and nothing on the
    /// error stream.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_failure_prints_an_empty_object_and_exits_zero() {
        let oversize = {
            let mut bytes =
                br#"{"session_id":"made-up-conversation-one","hook_event_name":"Stop","pad":""#
                    .to_vec();
            bytes.resize(usize::try_from(INPUT_LIMIT).expect("a size") + 1024, b'a');
            bytes.extend_from_slice(b"\"}");
            bytes
        };
        let unknown =
            r#"{"session_id":"made-up-conversation-one","hook_event_name":"MadeUpEvent"}"#;
        // Each row: what is wrong, the worker that stands, the agent's input, and whether the
        // input is one that the command goes on with to the worker.
        let rows: Vec<(&str, Worker, Input, bool)> = vec![
            (
                "a session with no worker",
                Worker::Unpublished,
                request(),
                true,
            ),
            ("a worker that is gone", Worker::Gone, request(), true),
            (
                "a worker that closes the connection",
                Worker::Closes,
                request(),
                true,
            ),
            (
                "a worker that never answers",
                Worker::Silent,
                request(),
                true,
            ),
            (
                "input that is not JSON",
                Worker::Silent,
                Input::Whole(b"{not json".to_vec()),
                false,
            ),
            (
                "empty input",
                Worker::Silent,
                Input::Whole(Vec::new()),
                false,
            ),
            (
                "an event the table lacks",
                Worker::Silent,
                Input::Whole(unknown.as_bytes().to_vec()),
                false,
            ),
            (
                "input over the size bound",
                Worker::Silent,
                Input::Whole(oversize),
                false,
            ),
            ("input that never ends", Worker::Silent, Input::Held, false),
        ];
        for (row, worker, input, goes_on) in rows {
            let temp = TempHost::create();
            let stood = stand(&temp, &worker);
            let session = stood.session.to_string();
            let ran = Run::of(&temp, input).in_session(&session).go().await;
            assert!(
                ran.quiet(),
                "{row}: printed {:?}, said {:?}, status {:?}, finished {}",
                ran.printed,
                ran.errors,
                ran.status,
                ran.finished
            );
            // An input that cannot be read, or names no event, never reaches the worker.
            if !goes_on {
                assert_eq!(stood.taken.load(Ordering::SeqCst), 0, "{row}");
            }
        }
    }

    /// A worker that answers the call with a refusal is as much a failure as one that is gone:
    /// the real worker of a session, reached by a command that is not inside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_that_refuses_the_call_changes_nothing_for_the_agent() {
        let temp = TempHost::create();
        let worker = refusing_worker(&temp);
        let session = worker.session.to_string();
        let ran = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished
        );
    }

    /// With neither session variable the command connects to nothing and returns at once, though a
    /// worker stands in the host tree; with the variable it makes the one connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_a_session_variable_nothing_is_connected() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Silent);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request()).go().await;
        assert!(ran.quiet(), "no variable: {:?}", ran.printed);
        // Only the attachment variable names no worker either.
        let ran = Run::of(&temp, request())
            .with_attachment("made-up-attachment")
            .go()
            .await;
        assert!(
            ran.quiet(),
            "only the attachment variable: {:?}",
            ran.printed
        );
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
        // The control: the same worker, the same input, and the variable that names the session.
        let ran = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(ran.quiet(), "the session variable: {:?}", ran.printed);
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }

    /// A worker that takes the connection and never answers cannot hold the command: it ends, with
    /// the empty object, inside the case's own limit, which is far over the command's deadline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_command_ends_against_a_worker_that_never_answers() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Silent);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished,
            ran.took
        );
        // The control: the worker did take the connection, so the time was spent waiting on it.
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }

    /// The bound is near half a second: the best of three whole runs against a worker that never
    /// answers is far under the two seconds that a bound of another size would take.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_whole_run_ends_near_half_a_second() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Silent);
        let session = stood.session.to_string();
        let runs = three_runs(&temp, &session, request).await;
        let best = best_of(&runs);
        assert!(
            best < Duration::from_millis(1500),
            "the best of three took {best:?}"
        );
        assert!(runs.iter().all(Ran::quiet), "a run was not quiet");
        assert_eq!(stood.taken.load(Ordering::SeqCst), 3);
    }

    /// A full output that nobody reads cannot hold the command past its deadline: it ends with
    /// status 0 inside the case's limit, in a session and outside one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_full_output_that_nobody_reads_does_not_hold_the_command() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Unpublished);
        let session = stood.session.to_string();
        let in_a_session = Run::of(&temp, request())
            .in_session(&session)
            .writing_to(Output::Full)
            .go()
            .await;
        assert!(
            in_a_session.calm() && in_a_session.took < Duration::from_millis(1500),
            "in a session: status {:?}, said {:?}, finished {} after {:?}",
            in_a_session.status,
            in_a_session.errors,
            in_a_session.finished,
            in_a_session.took
        );
        let outside = Run::of(&temp, request())
            .writing_to(Output::Full)
            .go()
            .await;
        assert!(
            outside.calm() && outside.took < Duration::from_millis(1500),
            "outside a session: status {:?}, said {:?}, finished {} after {:?}",
            outside.status,
            outside.errors,
            outside.finished,
            outside.took
        );
    }

    /// An input that arrives late, in full, leaves the call only what is left of the one deadline:
    /// the whole run ends near half a second against a worker that never answers, not near the
    /// 0.9 seconds of a separate bound for the input and another for the call. The time is the
    /// time of a run that sent its call: each run has a request of its own, so the call that the
    /// stand-in worker took, an `agent.signal.set` with the signal of that request and digests
    /// only, which it never answers, says which run sent it. The runs go on, three at a time and
    /// up to nine, until a set has a run that sent its call. Every run is quiet; every call is the
    /// signal of one request, taken once; and the best run that sent its call took under 0.7
    /// seconds. A machine so slow that no run can send its call inside its deadline sends none, and
    /// the case says so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_late_input_leaves_the_call_what_is_left_of_the_deadline() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Answers);
        let session = stood.session.to_string();
        let requests: Vec<String> = (0..9)
            .map(|number| {
                REQUEST.replace(
                    "made-up-command --flag",
                    &format!("made-up-command --flag-{number}"),
                )
            })
            .collect();
        let sent = |calls: &[Call], request: &str| {
            calls
                .iter()
                .any(|call| call.is_the_signal_of(stood.session, request))
        };
        let mut runs = Vec::new();
        for set in requests.chunks(3) {
            for request in set {
                let late = Input::Late(request.as_bytes().to_vec(), Duration::from_millis(300));
                runs.push(Run::of(&temp, late).in_session(&session).go().await);
            }
            let calls = calls_taken(&stood);
            if requests
                .iter()
                .take(runs.len())
                .any(|request| sent(&calls, request))
            {
                break;
            }
        }
        assert!(runs.iter().all(Ran::quiet), "a run was not quiet");
        let calls = calls_taken(&stood);
        let sent_by: Vec<&Ran> = runs
            .iter()
            .zip(&requests)
            .filter(|(_, request)| sent(&calls, request))
            .map(|(ran, _)| ran)
            .collect();
        // The control: every call is the signal of one request and each request has one at most.
        assert!(
            calls.len() == sent_by.len(),
            "the stand-in took {} calls, and {} of them are the signals of the requests of the runs",
            calls.len(),
            sent_by.len()
        );
        assert!(
            !sent_by.is_empty(),
            "none of {} runs sent its call before the command ended itself: a machine so slow that \
             the command cannot send its call inside its deadline loses the signal, and nothing \
             says so",
            runs.len()
        );
        let best = sent_by
            .iter()
            .map(|ran| ran.took)
            .min()
            .unwrap_or(Duration::MAX);
        assert!(
            best < Duration::from_millis(700),
            "the best of the runs that sent their call took {best:?}"
        );
    }

    /// With no session variable, an input that is held open is not read: the command ends at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_no_session_variable_a_held_input_is_not_read() {
        let temp = TempHost::create();
        let mut runs = Vec::new();
        for _ in 0..3 {
            runs.push(Run::of(&temp, Input::Held).go().await);
        }
        let best = best_of(&runs);
        assert!(
            best < BEFORE_THE_INPUT_BOUND,
            "the best of three took {best:?}"
        );
        assert!(runs.iter().all(Ran::quiet), "a run was not quiet");
    }

    /// The largest input, nested as deeply as it can be, gives the neutral end: no worker is
    /// reached, and the command does not fault on the depth.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_largest_input_with_deep_nesting_gives_the_neutral_end() {
        let head = br#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":"#;
        let tail = b"}";
        let depth = (usize::try_from(INPUT_LIMIT).expect("a size") - head.len() - tail.len()) / 2;
        let mut nested = head.to_vec();
        nested.resize(nested.len() + depth, b'[');
        nested.resize(nested.len() + depth, b']');
        nested.extend_from_slice(tail);
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Closes);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, Input::Whole(nested))
            .in_session(&session)
            .go()
            .await;
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished,
            ran.took
        );
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
    }

    /// A missing or a bad argument gives the neutral end, from the early entry and not from the
    /// parser, and the command makes no connection to the worker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_missing_or_bad_agent_name_gives_the_neutral_end() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Closes);
        let session = stood.session.to_string();
        let lines: &[&[&'static str]] = &[
            &["agent", "hook"],
            &["agent", "hook", "made-up-agent"],
            &["agent", "hook", "CLAUDE-CODE"],
            &["agent", "hook", ""],
        ];
        for line in lines {
            let ran = Run::of(&temp, request())
                .in_session(&session)
                .with_arguments(line)
                .go()
                .await;
            assert!(
                ran.quiet(),
                "{line:?}: printed {:?}, said {:?}, status {:?}, finished {}",
                ran.printed,
                ran.errors,
                ran.status,
                ran.finished
            );
        }
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
    }

    /// A command line that the parser reads, with an option before the command, ends the same way
    /// and sends the call: the stand-in worker took one call, `agent.signal.set` with the signal of
    /// the request and digests only, and it never answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_line_that_reaches_the_parser_ends_the_same_way() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Answers);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request())
            .in_session(&session)
            .with_arguments(&["--json", "agent", "hook", "claude-code"])
            .go()
            .await;
        let calls = calls_taken(&stood);
        assert!(
            calls.len() == 1 && calls[0].is_the_signal_of_the_request(stood.session),
            "the stand-in took {} calls: {:?}",
            calls.len(),
            calls.first().map(|call| call.method.as_str())
        );
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished
        );
    }

    /// A command line that the early entry takes ends the same way and sends the call, as the line
    /// that reaches the parser does: the work runs on a thread of its own on both paths. The
    /// stand-in worker took one call, `agent.signal.set` with the signal of the request and digests
    /// only, and it never answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_line_that_the_early_entry_takes_sends_the_call_and_ends_the_same_way() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Answers);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request()).in_session(&session).go().await;
        let calls = calls_taken(&stood);
        assert!(
            calls.len() == 1 && calls[0].is_the_signal_of_the_request(stood.session),
            "the stand-in took {} calls: {:?}",
            calls.len(),
            calls.first().map(|call| call.method.as_str())
        );
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished
        );
    }

    /// A line that holds a request for help is a person's question: the parser prints the usage,
    /// the command ends with status 0, and it makes no connection to the worker. The same line
    /// without the request is an agent's call and ends with the empty object after it connects.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_for_help_gets_the_usage_and_a_call_gets_the_empty_object() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Closes);
        let session = stood.session.to_string();
        let lines: &[&[&'static str]] = &[
            &["agent", "hook", "--help"],
            &["agent", "hook", "claude-code", "--help"],
            &["agent", "hook", "claude-code", "-h"],
        ];
        for line in lines {
            let ran = Run::of(&temp, request())
                .in_session(&session)
                .with_arguments(line)
                .go()
                .await;
            assert!(
                ran.calm() && ran.printed.contains("Usage: kr"),
                "{line:?}: printed {:?}, said {:?}, status {:?}, finished {}",
                ran.printed,
                ran.errors,
                ran.status,
                ran.finished
            );
        }
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
        let ran = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished
        );
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }

    /// A named pipe where the environment's identity file stands does not cost the run its
    /// deadline: the lookup does not wait for a writer, and the run ends at once, as it does with
    /// no file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_named_pipe_where_the_environment_id_file_stands_does_not_cost_the_deadline() {
        let temp = TempHost::create();
        let file = temp.paths().environment_id_file();
        let _ = std::fs::remove_file(&file);
        let made = made_a_named_pipe(&file);
        let stood = stand(&temp, &Worker::Unpublished);
        let session = stood.session.to_string();
        let runs = three_runs(&temp, &session, request).await;
        let best = best_of(&runs);
        assert!(best < QUICK, "the best of three took {best:?}");
        assert!(runs.iter().all(Ran::quiet), "a run was not quiet");
        // The control: the named pipe stood where the file does.
        assert!(made, "the named pipe was not made");
    }

    /// A closed output gives status 0 and an empty error stream: the command ignores a write that
    /// fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closed_output_gives_status_zero_and_an_empty_error_stream() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Unpublished);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request())
            .in_session(&session)
            .writing_to(Output::Closed)
            .go()
            .await;
        assert!(
            ran.calm(),
            "status {:?}, said {:?}, finished {}",
            ran.status,
            ran.errors,
            ran.finished
        );
        // The control: with the output read, the same run prints the empty object.
        let read = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(
            read.quiet(),
            "printed {:?}, said {:?}",
            read.printed,
            read.errors
        );
    }

    /// A command whose thread of the deadline cannot be started writes nothing, because nothing
    /// would bound a write: with an output that nobody reads, it still ends inside the case's limit
    /// with status 0 and an empty error stream, and on an output that is read it prints no byte.
    /// This needs the build with the `testing` feature, which these cases run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_no_thread_of_the_deadline_nothing_is_written() {
        let temp = TempHost::create();
        let ran = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_NO_WATCHDOG", "1")
            .writing_to(Output::Full)
            .go()
            .await;
        assert!(
            ran.calm(),
            "status {:?}, said {:?}, finished {} after {:?}",
            ran.status,
            ran.errors,
            ran.finished,
            ran.took
        );
        let read = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_NO_WATCHDOG", "1")
            .go()
            .await;
        assert!(
            read.calm() && read.printed.is_empty(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            read.printed,
            read.errors,
            read.status,
            read.finished
        );
        // The control: without the variable the same run prints the empty object.
        let control = Run::of(&temp, request()).go().await;
        assert!(
            control.quiet(),
            "printed {:?}, said {:?}",
            control.printed,
            control.errors
        );
    }

    /// A thread that writes the answer and is late for the deadline loses the agent nothing: the
    /// thread of the deadline writes the empty object itself, once, and ends the command with
    /// status 0. The build with the `testing` feature holds the writing thread, when the variable
    /// is set, until the answer is taken or four deadlines have passed. The control: the same run,
    /// which has no session and so has its answer at once, ended only at the deadline, so it was
    /// the held writer that it waited for; and it ended before the held writer could be freed, so
    /// it was the thread of the deadline that wrote.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_writer_that_is_late_leaves_the_empty_object_to_the_thread_of_the_deadline() {
        let temp = TempHost::create();
        let ran = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_HOLD_WRITER", "1")
            .go()
            .await;
        assert!(
            ran.quiet(),
            "printed {:?}, said {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished,
            ran.took
        );
        assert!(
            ran.took >= DEADLINE,
            "the run ended after {:?}, before the deadline: the writer was not held",
            ran.took
        );
        assert!(
            ran.took < DEADLINE * 3,
            "the run ended after {:?}: the held writer ended it, not the thread of the deadline",
            ran.took
        );
    }

    /// A writer that took the answer and is held before its write gives no answer, and the thread
    /// of the deadline, which lost the take, ends the command at the end of the grace: status 0, an
    /// empty output and an empty error stream, after the deadline plus the grace and before the
    /// held writer could be freed. The build with the `testing` feature holds the named thread
    /// after its take when the variable is set.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_writer_that_took_the_answer_and_is_held_gives_no_answer_at_the_end_of_the_grace() {
        let temp = TempHost::create();
        let ran = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_HOLD_AFTER_TAKE", "writer")
            .go()
            .await;
        assert!(
            ran.calm() && ran.printed.is_empty(),
            "printed {:?}, said {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished,
            ran.took
        );
        assert!(
            ran.took >= DEADLINE + WRITER_GRACE,
            "the run ended after {:?}, before the end of the grace",
            ran.took
        );
        assert!(
            ran.took < DEADLINE * 3,
            "the run ended after {:?}: the held writer was freed before the thread of the deadline ended it",
            ran.took
        );
    }

    /// A thread of the deadline that took the answer and is held before its write cannot hold the
    /// command: the writer, which lost the take, ends it at the end of the grace with status 0, an
    /// empty output and an empty error stream, before the held thread could be freed. The writer is
    /// held until the thread of the deadline has taken the answer, so that the thread of the
    /// deadline takes it first, and the build with the `testing` feature holds that thread after its
    /// take.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_thread_of_the_deadline_that_took_the_answer_and_is_held_is_ended_by_the_writer() {
        let temp = TempHost::create();
        let ran = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_HOLD_WRITER", "1")
            .with_variable("KR_TEST_HOOK_HOLD_AFTER_TAKE", "deadline")
            .go()
            .await;
        assert!(
            ran.calm() && ran.printed.is_empty(),
            "printed {:?}, said {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.errors,
            ran.status,
            ran.finished,
            ran.took
        );
        assert!(
            ran.took >= DEADLINE + WRITER_GRACE,
            "the run ended after {:?}, before the end of the grace",
            ran.took
        );
        assert!(
            ran.took < DEADLINE * 3,
            "the run ended after {:?}: the held thread of the deadline was freed before the writer ended it",
            ran.took
        );
    }

    /// A command whose writer cannot be started writes nothing: with an output that nobody reads it
    /// still ends inside the case's limit with status 0 and an empty error stream, and on an output
    /// that is read it prints no byte. This needs the build with the `testing` feature, which
    /// these cases run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_no_thread_of_the_writer_nothing_is_written() {
        let temp = TempHost::create();
        let ran = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_NO_WRITER", "1")
            .writing_to(Output::Full)
            .go()
            .await;
        assert!(
            ran.calm(),
            "status {:?}, said {:?}, finished {} after {:?}",
            ran.status,
            ran.errors,
            ran.finished,
            ran.took
        );
        let read = Run::of(&temp, request())
            .with_variable("KR_TEST_HOOK_NO_WRITER", "1")
            .go()
            .await;
        assert!(
            read.calm() && read.printed.is_empty(),
            "printed {:?}, said {:?}, status {:?}, finished {}",
            read.printed,
            read.errors,
            read.status,
            read.finished
        );
    }

    /// A panic in the work gives the agent the neutral answer, status 0 and an empty error stream:
    /// the command's panic hook says nothing. The build with the `testing` feature panics at the
    /// start of the work when the variable is set. The control: the panic came before the call,
    /// which the same run without the variable does send.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panic_in_the_work_gives_the_neutral_answer_and_an_empty_error_stream() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Answers);
        let session = stood.session.to_string();
        let ran = Run::of(&temp, request())
            .in_session(&session)
            .with_variable("KR_TEST_HOOK_PANIC", "1")
            .go()
            .await;
        assert!(ran.errors.is_empty(), "said {:?}", ran.errors);
        assert!(
            ran.quiet(),
            "printed {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.status,
            ran.finished,
            ran.took
        );
        assert!(
            calls_taken(&stood).is_empty(),
            "the call was sent: the panic did not come first"
        );
        let control = Run::of(&temp, request()).in_session(&session).go().await;
        assert!(
            control.quiet(),
            "printed {:?}, said {:?}",
            control.printed,
            control.errors
        );
        assert_eq!(calls_taken(&stood).len(), 1);
    }

    /// A release that another program holds exclusively, as a removal does, gives the neutral end
    /// at once: the command does not wait for it and makes no connection to the worker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_hold_gives_the_neutral_end_at_once() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Closes);
        let session = stood.session.to_string();
        let store = Store::create();
        let busy = std::fs::File::open(&store.manifest).expect("the release's manifest");
        let locked = rustix::fs::flock(&busy, rustix::fs::FlockOperation::NonBlockingLockExclusive);
        let mut runs = Vec::new();
        for _ in 0..3 {
            runs.push(
                Run::of(&temp, request())
                    .in_session(&session)
                    .with_program(&store.program)
                    .go()
                    .await,
            );
        }
        let best = best_of(&runs);
        assert!(
            best < QUICK,
            "the best of three took {best:?} (the case's lock was taken: {})",
            locked.is_ok()
        );
        assert!(runs.iter().all(Ran::quiet), "a run was not quiet");
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
        // The control: with the hold free, the same copy makes its one connection.
        drop(busy);
        let free = Run::of(&temp, request())
            .in_session(&session)
            .with_program(&store.program)
            .go()
            .await;
        assert!(
            free.quiet(),
            "printed {:?}, said {:?}",
            free.printed,
            free.errors
        );
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }

    /// The cost of a whole call, in a run by name: with no session variable, in a session whose
    /// worker answers with a refusal, and in a session whose worker never answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "measures the cost of a call; run by name with --ignored and --nocapture"]
    async fn the_cost_of_a_call() {
        fn report(label: &str, mut times: Vec<Duration>) {
            times.sort();
            let median = (times[(times.len() - 1) / 2] + times[times.len() / 2]) / 2;
            let largest = times[times.len() - 1];
            println!(
                "== cost {label}: median {:.1} ms, largest {} ms over {} runs",
                median.as_secs_f64() * 1000.0,
                largest.as_millis(),
                times.len()
            );
        }
        let one_ms = Duration::from_millis(1);
        let temp = TempHost::create();
        let mut without = Vec::new();
        for _ in 0..20 {
            let ran = Run::of(&temp, Input::Whole(b"{}".to_vec()))
                .polled_every(one_ms)
                .go()
                .await;
            assert!(ran.quiet(), "no session: {:?}", ran.printed);
            without.push(ran.took);
        }
        report("with no session variable", without);
        let worker = refusing_worker(&temp);
        let session = worker.session.to_string();
        let mut answering = Vec::new();
        for _ in 0..20 {
            let ran = Run::of(&temp, request())
                .in_session(&session)
                .polled_every(one_ms)
                .go()
                .await;
            assert!(ran.quiet(), "a refusing worker: {:?}", ran.printed);
            answering.push(ran.took);
        }
        report("in a session whose worker refuses the call", answering);
        let quiet_temp = TempHost::create();
        let silent = stand(&quiet_temp, &Worker::Silent);
        let silent_session = silent.session.to_string();
        let mut waiting = Vec::new();
        for _ in 0..20 {
            let ran = Run::of(&quiet_temp, request())
                .in_session(&silent_session)
                .polled_every(one_ms)
                .go()
                .await;
            assert!(ran.quiet(), "a silent worker: {:?}", ran.printed);
            waiting.push(ran.took);
        }
        report("in a session whose worker never answers", waiting);
    }
}
