//! `kr agent hook`: what an agent's event becomes, and that the command never stops the agent.
//!
//! Every input here is a made-up value: an event as the agents document it, with no real
//! conversation text and no real identity. The cases that run the command start a copy of `kr` on
//! the internal disk against a host tree of their own, with a worker stand-in that the case itself
//! holds, and nothing outside that tree is read or written.

use kr_cli::agent_hook::signal_for;
use kr_protocol::ids::SessionId;
use kr_protocol::scalars::Uuid;
use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState, SignalAgent};

const REQUEST: &str = r#"{"session_id":"made-up-conversation-one","transcript_path":"/made/up/transcript.jsonl","cwd":"/made/up","permission_mode":"default","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

/// The end of the same call: the members arrive in another order, with a result beside them.
const ENDED: &str = r#"{"hook_event_name":"PostToolUse","tool_response":{"output":"made-up output"},"tool_input":{"description":"made-up words","command":"made-up-command --flag"},"tool_name":"MadeUpTool","tool_use_id":"made-up-call-one","session_id":"made-up-conversation-one","cwd":"/made/up"}"#;

const DENIED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionDenied","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"reason":"made-up reason"}"#;

const OTHER_CALL: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"another-made-up-command","description":"made-up words"}}"#;

const OTHER_TOOL: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PermissionRequest","tool_name":"AnotherMadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

const OTHER_CONVERSATION: &str = r#"{"session_id":"made-up-conversation-two","hook_event_name":"PermissionRequest","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"}}"#;

const FAILED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PostToolUseFailure","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"error":"made-up error","is_interrupt":false}"#;

const INTERRUPTED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PostToolUseFailure","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag","description":"made-up words"},"error":"made-up error","is_interrupt":true}"#;

const PROMPT: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"UserPromptSubmit","prompt":"made-up prompt text"}"#;

const STOP: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Stop","stop_hook_active":false}"#;

const STOP_FAILED: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"StopFailure","error":"made-up error"}"#;

const PERMISSION_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"permission_prompt","message":"made-up notice words"}"#;

const IDLE_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"idle_prompt","message":"made-up notice words"}"#;

const OTHER_NOTICE: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Notification","notification_type":"made_up_kind","message":"made-up notice words"}"#;

const ELICITATION: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Elicitation","mcp_server_name":"made-up-server","message":"made-up question words","mode":"form","elicitation_id":"made-up-elicitation-one"}"#;

const ELICITATION_RESULT: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"ElicitationResult","mcp_server_name":"made-up-server","action":"accept","content":{"made-up-field":"made-up answer"},"elicitation_id":"made-up-elicitation-one"}"#;

const OTHER_ELICITATION: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"Elicitation","mcp_server_name":"made-up-server","message":"made-up question words","elicitation_id":"made-up-elicitation-two"}"#;

const BEFORE_TOOL: &str = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PreToolUse","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag"}}"#;

const SESSION_END: &str =
    r#"{"session_id":"made-up-conversation-one","hook_event_name":"SessionEnd","reason":"other"}"#;

const CODEX_REQUEST: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","cwd":"/made/up","hook_event_name":"PermissionRequest","model":"made-up-model","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag"}}"#;

const CODEX_ENDED: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"PostToolUse","tool_name":"MadeUpTool","tool_input":{"command":"made-up-command --flag"},"tool_response":"made-up output","tool_use_id":"made-up-call-two"}"#;

const CODEX_PROMPT: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"UserPromptSubmit","prompt":"made-up prompt text"}"#;

const CODEX_STOP: &str = r#"{"session_id":"made-up-thread-one","turn_id":"made-up-turn-one","hook_event_name":"Stop","last_assistant_message":"made-up words"}"#;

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

fn key_of(params: &AgentSignalSetParams) -> [u8; 32] {
    *params
        .key
        .0
        .as_ref()
        .expect("the signal has a key")
        .as_bytes()
}

/// Every event of each agent that the table names becomes the state it means, with a key exactly
/// where the state names a wait, and an event that it does not name becomes nothing.
#[test]
fn each_event_becomes_the_state_it_means() {
    use AgentSignalState::{Blocked, Clear, Done, Idle, Working};
    let rows: &[(SignalAgent, &str, Option<AgentSignalState>)] = &[
        (SignalAgent::ClaudeCode, REQUEST, Some(Blocked)),
        (SignalAgent::ClaudeCode, DENIED, Some(Clear)),
        (SignalAgent::ClaudeCode, ENDED, Some(Clear)),
        (SignalAgent::ClaudeCode, FAILED, Some(Clear)),
        (SignalAgent::ClaudeCode, INTERRUPTED, Some(Idle)),
        (SignalAgent::ClaudeCode, ELICITATION, Some(Blocked)),
        (SignalAgent::ClaudeCode, ELICITATION_RESULT, Some(Clear)),
        (SignalAgent::ClaudeCode, PROMPT, Some(Working)),
        (SignalAgent::ClaudeCode, STOP, Some(Done)),
        (SignalAgent::ClaudeCode, STOP_FAILED, Some(Idle)),
        (SignalAgent::ClaudeCode, IDLE_NOTICE, Some(Idle)),
        (SignalAgent::ClaudeCode, SESSION_END, Some(Idle)),
        (SignalAgent::ClaudeCode, PERMISSION_NOTICE, None),
        (SignalAgent::ClaudeCode, OTHER_NOTICE, None),
        (SignalAgent::ClaudeCode, BEFORE_TOOL, None),
        (SignalAgent::Codex, CODEX_REQUEST, Some(Blocked)),
        (SignalAgent::Codex, CODEX_ENDED, Some(Clear)),
        (SignalAgent::Codex, CODEX_PROMPT, Some(Working)),
        (SignalAgent::Codex, CODEX_STOP, Some(Done)),
        // An event that one agent has and the other does not name changes nothing for the other.
        (SignalAgent::Codex, STOP_FAILED, None),
        (SignalAgent::Codex, SESSION_END, None),
    ];
    for (agent, input, expected) in rows {
        let sent = signal(*agent, input);
        assert_eq!(
            sent.as_ref().map(|sent| sent.state),
            *expected,
            "{agent:?}: {input}"
        );
        if let Some(sent) = sent {
            assert!(sent.is_well_formed(), "{agent:?}: {input}");
            assert_eq!(sent.agent, *agent);
            assert_eq!(sent.session_id, session());
        }
    }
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
    let lenient = r#"{"session_id":"made-up-conversation-one","hook_event_name":"PostToolUseFailure","is_interrupt":"yes","tool_name":4,"unknown":{"deeper":[1,2]}}"#;
    assert_eq!(
        claude(lenient).expect("a signal").state,
        AgentSignalState::Clear
    );
}

/// A permission request and the end of the same call give the same key, however the members of
/// the input are ordered and whatever else the end carries, and two different calls give two keys.
#[test]
fn a_request_and_the_end_of_the_same_call_give_one_key_and_two_calls_two() {
    let request = key_of(&claude(REQUEST).expect("a request"));
    assert_eq!(key_of(&claude(ENDED).expect("an end")), request);
    assert_eq!(key_of(&claude(DENIED).expect("a denial")), request);
    assert_eq!(key_of(&claude(FAILED).expect("a failure")), request);
    assert_ne!(request, [0; 32]);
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
    // An elicitation is told by its own identity, and it ends with its own result.
    let asked = key_of(&claude(ELICITATION).expect("a question"));
    assert_eq!(
        key_of(&claude(ELICITATION_RESULT).expect("an answer")),
        asked
    );
    assert_ne!(
        key_of(&claude(OTHER_ELICITATION).expect("a question")),
        asked
    );
    assert_ne!(asked, request);
    // The same call of the other agent is told from this agent's.
    assert_ne!(
        key_of(&signal(SignalAgent::Codex, CODEX_REQUEST).expect("a request")),
        request
    );
    assert_eq!(
        key_of(&signal(SignalAgent::Codex, CODEX_ENDED).expect("an end")),
        key_of(&signal(SignalAgent::Codex, CODEX_REQUEST).expect("a request"))
    );
}

/// The permission notice sends nothing, where the permission request of the same conversation
/// sends a wait: the notice comes after a pause, so it cannot be the start of a wait.
#[test]
fn the_permission_notice_sends_nothing() {
    assert_eq!(
        claude(REQUEST).expect("a request").state,
        AgentSignalState::Blocked
    );
    assert!(claude(PERMISSION_NOTICE).is_none());
    assert_eq!(
        claude(IDLE_NOTICE).expect("an idle notice").state,
        AgentSignalState::Idle
    );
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
        INTERRUPTED,
        PROMPT,
        STOP,
        STOP_FAILED,
        IDLE_NOTICE,
        ELICITATION,
        ELICITATION_RESULT,
        SESSION_END,
        CODEX_REQUEST,
        CODEX_ENDED,
        CODEX_PROMPT,
        CODEX_STOP,
    ];
    for input in inputs {
        let agent = if input.contains("turn_id") {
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

#[cfg(unix)]
mod running {
    //! The command as a program: what it prints and how it ends, against workers of every kind.

    use std::io::{Read as _, Write as _};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use kr_cli::agent_hook::INPUT_LIMIT;
    use kr_ipc::endpoint::Listener;
    use kr_ipc::testing::TempHost;
    use kr_ipc::testing::started_environment::StartedEnvironment;
    use kr_ipc::verify::WorkerIdentity;
    use kr_protocol::hello::PROTOCOL_VERSION;
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::{ControllerGeneration, SessionEpoch, SessionId};
    use kr_protocol::scalars::TimestampMs;
    use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
    use kr_protocol::worker::WorkerDescriptor;
    use kr_worker::pty::ShellCommand;
    use kr_worker::runtime::SessionRuntime;
    use kr_worker::service::{ServiceBinding, WorkerService};
    use kr_worker::session::{Session, SessionConfig};

    use super::REQUEST;

    /// How long a run may take in these cases: far over the command's own bound of half a second.
    const OWN_LIMIT: Duration = Duration::from_secs(3);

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
        /// The agent writes nothing and keeps its end open.
        Held,
    }

    /// How a run ended.
    struct Ran {
        /// Whether the command ended within the case's own limit.
        finished: bool,
        printed: String,
        status: Option<i32>,
        took: Duration,
    }

    impl Ran {
        /// The command ended in time, printed an empty object and exited with status 0.
        fn quiet(&self) -> bool {
            self.finished && self.printed == "{}\n" && self.status == Some(0)
        }
    }

    /// Runs `kr agent hook claude-code` in the host tree `temp`, with the session variables given.
    async fn hook(
        temp: &TempHost,
        session: Option<&str>,
        attachment: Option<&str>,
        input: Input,
    ) -> Ran {
        let mut command = Command::new(binary());
        StartedEnvironment::within(temp.root()).apply(&mut command);
        command
            .args(["agent", "hook", "claude-code"])
            .env("KR_RUNTIME_DIR", temp.paths().runtime_root())
            .env("KR_STATE_DIR", temp.paths().state_root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(session) = session {
            command.env("KR_SESSION", session);
        }
        if let Some(attachment) = attachment {
            command.env("KR_ATTACHMENT", attachment);
        }
        let started = Instant::now();
        let mut child = command.spawn().expect("the command starts");
        let mut agents_end = child.stdin.take().expect("a pipe");
        // The write is on a thread of its own: the command stops reading at its size bound, and a
        // write that is larger than that must not hold the case.
        let held = match input {
            Input::Whole(bytes) => {
                std::thread::spawn(move || {
                    let _ = agents_end.write_all(&bytes);
                });
                None
            }
            Input::Held => Some(agents_end),
        };
        // The case waits for the command's end, and not past its own limit: a command that is
        // still running then is left to end when the worker stand-in is dropped at the case's end.
        let mut ended = None;
        while started.elapsed() < OWN_LIMIT {
            if let Some(status) = child.try_wait().expect("the command can be asked") {
                ended = Some(status);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let took = started.elapsed();
        drop(held);
        let Some(status) = ended else {
            // Reaped by a thread of its own whenever it does end.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ran {
                finished: false,
                printed: String::new(),
                status: None,
                took,
            };
        };
        let mut printed = String::new();
        child
            .stdout
            .take()
            .expect("a pipe")
            .read_to_string(&mut printed)
            .expect("what it printed");
        Ran {
            finished: true,
            printed,
            status: status.code(),
            took,
        }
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
    }

    /// A worker of one kind in `temp`, and the number of connections it took.
    struct Stood {
        session: SessionId,
        taken: Arc<AtomicUsize>,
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

    fn descriptor(temp: &TempHost, display: u64) -> (WorkerDescriptor, kr_ipc::paths::Endpoint) {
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
        (descriptor, endpoint)
    }

    fn stand(temp: &TempHost, kind: &Worker) -> Stood {
        let taken = Arc::new(AtomicUsize::new(0));
        if matches!(kind, Worker::Unpublished) {
            return Stood {
                session: SessionId::new(kr_ipc::new_uuid()),
                taken,
                serving: None,
            };
        }
        let (descriptor, endpoint) = descriptor(temp, 1);
        kr_ipc::descriptor::publish(&temp.environment(), &descriptor)
            .expect("publishes the descriptor");
        let session = descriptor.session_id;
        let serving = match kind {
            Worker::Unpublished | Worker::Gone => None,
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
            serving,
        }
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

    /// Every way the hook can fail ends the same: the empty object and status 0.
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
        let request = || Input::Whole(REQUEST.as_bytes().to_vec());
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
            let ran = hook(&temp, Some(&session), None, input).await;
            assert!(
                ran.quiet(),
                "{row}: printed {:?}, status {:?}, finished {}",
                ran.printed,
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
        let ran = hook(
            &temp,
            Some(&session),
            None,
            Input::Whole(REQUEST.as_bytes().to_vec()),
        )
        .await;
        assert!(
            ran.quiet(),
            "printed {:?}, status {:?}, finished {}",
            ran.printed,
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
        let ran = hook(&temp, None, None, Input::Whole(REQUEST.as_bytes().to_vec())).await;
        assert!(ran.quiet(), "no variable: {:?}", ran.printed);
        // Only the attachment variable names no worker either.
        let ran = hook(
            &temp,
            None,
            Some("made-up-attachment"),
            Input::Whole(REQUEST.as_bytes().to_vec()),
        )
        .await;
        assert!(
            ran.quiet(),
            "only the attachment variable: {:?}",
            ran.printed
        );
        assert_eq!(stood.taken.load(Ordering::SeqCst), 0);
        // The control: the same worker, the same input, and the variable that names the session.
        let ran = hook(
            &temp,
            Some(&session),
            None,
            Input::Whole(REQUEST.as_bytes().to_vec()),
        )
        .await;
        assert!(ran.quiet(), "the session variable: {:?}", ran.printed);
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }

    /// The one connection and the call end within the bound against a worker that takes the
    /// connection and never answers; the case holds its own limit well over the bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_total_bound_holds_against_a_worker_that_never_answers() {
        let temp = TempHost::create();
        let stood = stand(&temp, &Worker::Silent);
        let session = stood.session.to_string();
        let ran = hook(
            &temp,
            Some(&session),
            None,
            Input::Whole(REQUEST.as_bytes().to_vec()),
        )
        .await;
        assert!(
            ran.quiet(),
            "printed {:?}, status {:?}, finished {} after {:?}",
            ran.printed,
            ran.status,
            ran.finished,
            ran.took
        );
        assert!(ran.took < OWN_LIMIT, "it took {:?}", ran.took);
        // The control: the worker did take the connection, so the time was spent waiting on it.
        assert_eq!(stood.taken.load(Ordering::SeqCst), 1);
    }
}
