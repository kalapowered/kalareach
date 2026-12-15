//! The launch surface and command results that `kr status` and `kr wait` read from a managed session.
//!
//! The reference bridge lets the test choose when the reader enters a prompt, proves its queues
//! or reports a command. The worker answers the real command line.

#![cfg(unix)]

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    AttachmentId, BuildId, ConnectionId, ControllerGeneration, InputLeaseEpoch, SessionEpoch,
    SessionId,
};
use kr_protocol::root::{
    CwdRevision, EditorBufferRevision, EditorKeymap, EditorState, FenceAcknowledgement,
    KeyQueueSnapshot, PendingReaderInput, PromptGeneration, QueueDrainReport, ReaderContext,
    ReaderRevision, RootCommandBlockParams, RootEditorEnterParams, RootEditorFenceResult,
};
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64};
use kr_protocol::session::{ClosureReason, Dimensions, DisplayNumber, ShellMode};
use kr_protocol::worker::WorkerDescriptor;
use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
use kr_shell_integration::contract::fence::LeaseView;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::contract::requests::{BridgeAnswer, WorkerRequest};
use kr_shell_integration::contract::transport::{
    EventOutcome, HandshakeOutcome, WorkerExpectation,
};
use kr_shell_integration::host::endpoint::HostEndpoint;
use kr_shell_integration::host::scripted::{
    ReferenceShell, ScriptedBridge, ToBridge, qualified_hello,
};
use kr_worker::fence::FenceDriver;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use serde_json::Value;

mod support;

use support::kr;

/// How long the test waits for a frame the worker should already have sent.
const SOON: Duration = Duration::from_secs(5);
const PROCESS_LIMIT: Duration = Duration::from_secs(30);

/// The numbers the scripted reader reports, all different, so that a report that reads one for
/// another shows.
const PROMPT: u64 = 12;
const START: u64 = 1_700_000_000_000;
const BUFFER: u64 = 3;
const DIRECTORY: u64 = 5;

/// A managed session this test hosts, with its descriptor published where `kr` finds it and its
/// reader scripted by this test.
struct Hosted {
    session_id: SessionId,
    runtime: Arc<SessionRuntime>,
    bridge: ScriptedBridge,
    service: Arc<WorkerService>,
    serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    bridge_task: tokio::task::JoinHandle<()>,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Hosted {
    /// Reads the next frame the worker sends the reader, or fails.
    async fn next(&mut self) -> ToBridge {
        tokio::time::timeout(SOON, self.bridge.recv())
            .await
            .expect("the worker answered")
            .expect("a frame")
    }

    /// Attaches a terminal that is not on any connection `kr` makes, and gives it the keys.
    fn hold_the_keys(&self) -> AttachmentId {
        let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        let params = SessionAttachParams {
            session_id: self.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested,
        };
        let mut session = self.runtime.session();
        session
            .attach(&params, params.requested.clone(), attachment_id)
            .expect("attaches");
        session
            .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the keys");
        attachment_id
    }

    /// The reader enters the primary prompt `PROMPT` with an empty buffer, and the worker has
    /// handled it when this returns.
    async fn enters_the_prompt(&mut self) {
        self.bridge
            .send_event(BridgeEvent::EditorEnter(RootEditorEnterParams {
                session_id: self.session_id,
                root_process: kr_ipc::identity::current_process_start_identity()
                    .expect("this process"),
                prompt_generation: PromptGeneration::new(PROMPT),
                reader_revision: ReaderRevision::new(1),
                reader_context: ReaderContext::Primary,
                editor: editor_state(),
                cwd_revision: CwdRevision::new(DIRECTORY),
            }))
            .await
            .expect("enters");
        // The worker acknowledges this block after it handles the prompt.
        self.report(PROMPT, START, None).await;
    }

    /// A start has no status. The corresponding end repeats its line and start stamp.
    async fn report(&mut self, line: u64, start: u64, status: Option<u64>) {
        let generation = PromptGeneration::new(line);
        let block = RootCommandBlockParams {
            session_id: self.session_id,
            prompt_generation: generation,
            command: "true".to_owned(),
            started_at_ms: TimestampMs::new(start),
            duration_ms: Nullable(status.map(|_| DurationMs::new(4_200))),
            exit_status: Nullable(status.map(U64::new)),
            cwd: "/tmp".to_owned(),
            cwd_revision: CwdRevision::new(DIRECTORY),
        };
        tokio::time::timeout(SOON, async {
            self.bridge
                .send_event(BridgeEvent::CommandBlock(Box::new(block)))
                .await
                .expect("reports");
            loop {
                if let ToBridge::EventResult { result, .. } = self.next().await
                    && let EventOutcome::CommandBlockRecorded(record) = *result
                {
                    assert_eq!(record.prompt_generation, generation);
                    return;
                }
            }
        })
        .await
        .expect("the worker acknowledges the command block");
    }

    /// The reader answers the worker's request for a fence, and the worker publishes it.
    async fn proves_a_fence(&mut self) {
        let fence_id = loop {
            if let ToBridge::Request { request, .. } = self.next().await
                && let WorkerRequest::Fence(params) = *request
            {
                break params.fence_id;
            }
        };
        self.bridge
            .answer(
                kr_protocol::ids::RequestId::new(0),
                BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(FenceAcknowledgement {
                    fence_id,
                    prompt_generation: PromptGeneration::new(PROMPT),
                    reader_revision: ReaderRevision::new(1),
                    reader_context: ReaderContext::Primary,
                    queues: QueueDrainReport::CLEAR,
                    snapshot: KeyQueueSnapshot::drained(),
                    editor: EditorState {
                        buffer_revision: EditorBufferRevision::new(BUFFER),
                        ..editor_state()
                    },
                    cwd_revision: CwdRevision::new(DIRECTORY),
                })),
            )
            .await
            .expect("acknowledges");
        loop {
            if let ToBridge::FencePublished(published) = self.next().await {
                assert!(
                    matches!(published, kr_protocol::root::FencePublication::Published(_)),
                    "the fence was withheld: {published:?}"
                );
                return;
            }
        }
    }

    fn command(&self, arguments: &[&str]) -> tokio::process::Command {
        let root = self.temp.root();
        let mut command = std::process::Command::new(kr());
        StartedEnvironment::within(root).apply(&mut command);
        command
            .args(arguments)
            .current_dir(root)
            .env("KR_RUNTIME_DIR", self.temp.paths().runtime_root())
            .env("KR_STATE_DIR", self.temp.paths().state_root())
            .stdin(Stdio::null());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        command
    }

    async fn kr(&self, arguments: &[&str]) -> std::process::Output {
        tokio::time::timeout(PROCESS_LIMIT, self.command(arguments).output())
            .await
            .expect("kr finishes")
            .expect("runs kr")
    }

    /// The worker has bound the first question when it reaches the lease. Only then may
    /// the reader send the reports that decide this wait.
    async fn paused_wait(
        &self,
        arguments: &[&str],
    ) -> (tokio::process::Child, std::sync::mpsc::Sender<()>) {
        let (bound, resume) = self.service.pause_a_command_result_before_its_lease();
        let child = self
            .command(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("starts kr wait");
        tokio::time::timeout(PROCESS_LIMIT, bound)
            .await
            .expect("the wait reaches the worker")
            .expect("the worker binds the wait");
        (child, resume)
    }

    async fn bound_wait(&self, arguments: &[&str]) -> tokio::process::Child {
        let (child, resume) = self.paused_wait(arguments).await;
        resume.send(()).expect("resumes the worker");
        child
    }

    async fn wait_output(self, child: tokio::process::Child, code: i32) -> Vec<u8> {
        let result = tokio::time::timeout(PROCESS_LIMIT, child.wait_with_output()).await;
        self.close().await;
        let output = result.expect("kr wait finishes").expect("reads kr wait");
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        output.stdout
    }

    fn request_close(&self) {
        self.runtime
            .close(ClosureReason::CloseRequested)
            .1
            .release();
    }

    async fn close(self) {
        self.request_close();
        tokio::time::timeout(PROCESS_LIMIT, self.runtime.wait_closed())
            .await
            .expect("the session closes");
    }

    /// The `--json` document `kr status` prints for this session.
    async fn status(&self) -> Value {
        let output = self.kr(&["--json", "status", "1"]).await;
        assert!(
            output.status.success(),
            "kr status failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("kr status prints a document")
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // An assertion can fail before close. A second request joins the first.
        self.request_close();
        self.serving.abort();
        self.bridge_task.abort();
    }
}

fn editor_state() -> EditorState {
    EditorState {
        buffer_empty: true,
        buffer_revision: EditorBufferRevision::new(1),
        keymap: EditorKeymap::Emacs,
        pending: PendingReaderInput::NONE,
    }
}

/// Hosts a managed session whose reader has registered and whose hooks are live, with no prompt
/// entered yet.
async fn hosted() -> Hosted {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display = DisplayNumber::new(1);
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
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
    // No controller connects in this suite, so the key a generation token would be checked against
    // is a fresh one rather than the environment's own.
    let controller_public_key = *kr_crypto::keys::AuthorisationKeyPair::generate()
        .expect("an authorisation key")
        .public();

    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        // A program that reads its input and says nothing.
        shell: kr_worker::testing::posix_script("exec cat"),
        shell_mode: ShellMode::Managed,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();

    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    // The machine reads a clock that only this test could move, and this test never moves it, so
    // none of its deadlines passes because the test was slow to answer on a loaded machine.
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        clock,
    ));
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );
    let server = kr_worker::fence::bridge::BridgeServer::new(
        Arc::clone(&runtime),
        host_endpoint,
        WorkerExpectation {
            session_id,
            // The reference bridge runs in this process, so this process is the root shell the
            // worker expects on its endpoint.
            root_process: process.clone(),
            supported_editor_abis: vec!["zle-5.9".to_owned()],
            supported_integration_versions: vec!["1".to_owned()],
            launched_package: None,
            already_registered: false,
            gesture: kr_shell_integration::contract::events::EofGesture::default(),
        },
    );
    let bridge_task = tokio::spawn(server.serve());
    let declared = ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.9");
    let hello = qualified_hello(&declared, session_id, &address, process.clone(), &secret)
        .expect("a hello");
    let (mut bridge, outcome) =
        tokio::time::timeout(SOON, ScriptedBridge::connect(&address, &hello))
            .await
            .expect("the worker accepted a connection")
            .expect("connects");
    assert!(
        matches!(outcome, HandshakeOutcome::Accepted(_)),
        "a qualified root shell registers: {outcome:?}"
    );
    // The user's startup files have run and the integration's own hooks are live.
    bridge
        .send_event(BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: PromptGeneration::new(1),
            modules: Vec::new(),
        }))
        .await
        .expect("reports");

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
                controller_public_key,
                controller_generation: ControllerGeneration::new(1),
                build_id: BuildId::new("kr-test/0").expect("a build identifier"),
                journal_path: Some(environment.journal_database(session_id)),
            },
        )
        .expect("a service"),
    );
    let serving = tokio::spawn(Arc::clone(&service).serve(listener));
    kr_ipc::descriptor::publish(
        &environment,
        &WorkerDescriptor {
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
        },
    )
    .expect("publishes the descriptor");
    Hosted {
        temp,
        session_id,
        runtime,
        bridge,
        service,
        serving,
        bridge_task,
    }
}

/// KR-REQ-13.11: `kr status` reports the launch surface the session's worker answers. A reader at
/// an empty prompt that nobody holds the keys at has no fence, and its input is free; once another
/// connection holds the keys and the reader proves its queues, the surface is verified at that
/// prompt with the numbers the reader reported, and the input is held elsewhere, since `kr status`
/// holds no attachment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_status_reports_the_launch_surface_the_worker_answers() {
    let mut hosted = hosted().await;
    hosted.enters_the_prompt().await;

    let free = hosted.status().await;
    let surface = &free["launch_surface"];
    assert_eq!(
        surface["session_id"],
        hosted.session_id.to_string(),
        "{free}"
    );
    assert_eq!(surface["input"], "free", "{free}");
    assert_eq!(surface["editor"]["state"], "unverified", "{free}");
    assert_eq!(surface["editor"]["reason"], "no_fence", "{free}");
    assert_eq!(surface["shell"], "zsh", "{free}");
    assert!(surface["offers"].is_array(), "{free}");
    assert!(free.get("launch_surface_unread").is_none(), "{free}");

    let _holder = hosted.hold_the_keys();
    hosted.proves_a_fence().await;
    let held = hosted.status().await;
    let surface = &held["launch_surface"];
    assert_eq!(surface["editor"]["state"], "verified", "{held}");
    assert_eq!(
        surface["editor"]["prompt_generation"],
        PROMPT.to_string(),
        "{held}"
    );
    assert_eq!(
        surface["editor"]["buffer_revision"],
        BUFFER.to_string(),
        "{held}"
    );
    assert_eq!(
        surface["editor"]["cwd_revision"],
        DIRECTORY.to_string(),
        "{held}"
    );
    assert_eq!(surface["input"], "held_elsewhere", "{held}");

    // The line a person reads names the same numbers.
    let output = hosted.kr(&["status", "1"]).await;
    assert!(output.status.success());
    let printed = String::from_utf8_lossy(&output.stdout);
    let line = format!(
        "launch surface: verified at prompt {PROMPT} (buffer {BUFFER}, directory {DIRECTORY}); input held elsewhere"
    );
    assert!(printed.contains(&line), "{printed}");
    hosted.close().await;
}

/// KR-REQ-13.10: a session's row names the application in its foreground, in the line a person
/// reads and in the document a script reads, and names none once the foreground is no application.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_10_status_names_the_application_in_the_foreground() {
    let hosted = hosted().await;

    let at_the_prompt = hosted.status().await;
    assert_eq!(
        at_the_prompt["application"],
        Value::Null,
        "no application holds the foreground yet: {at_the_prompt}"
    );

    hosted
        .runtime
        .session()
        .set_application(Some("claude".to_owned()));
    let named = hosted.status().await;
    assert_eq!(named["application"], "claude", "{named}");
    let output = hosted.kr(&["status", "1"]).await;
    assert!(output.status.success());
    let printed = String::from_utf8_lossy(&output.stdout);
    let row = printed
        .lines()
        .next()
        .unwrap_or_else(|| panic!("a session line: {printed}"));
    assert!(row.contains("claude"), "the line names it: {row}");

    hosted.runtime.session().set_application(None);
    let back = hosted.status().await;
    assert_eq!(back["application"], Value::Null, "{back}");
    hosted.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_reports_the_first_matching_end_and_exits_successfully_for_a_nonzero_status() {
    let mut host = hosted().await;
    host.report(PROMPT, START, None).await;
    let wait = host
        .bound_wait(&["wait", "1", "--timeout", "15s", "--json"])
        .await;
    host.report(PROMPT, START, None).await;
    host.report(PROMPT, START + 1, Some(91)).await;
    host.report(PROMPT, START, Some(7)).await;
    host.report(PROMPT, START, Some(92)).await;

    let output = host.wait_output(wait, 0).await;
    let document: Value = serde_json::from_slice(&output).expect("one command result");
    assert_eq!(
        document,
        serde_json::json!({
            "outcome": "ended",
            "exit_status": 7,
            "duration_ms": 4_200,
            "started_at_ms": START,
            "ended_at_ms": START + 4_200
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_selects_at_the_first_worker_read_even_when_both_commands_end_before_the_reply() {
    const NEXT: u64 = START + 5_000;
    for ended_before_read in [false, true] {
        let mut host = hosted().await;
        host.report(PROMPT, START, None).await;
        if ended_before_read {
            host.report(PROMPT, START, Some(7)).await;
        }

        let (mut wait, resume) = host
            .paused_wait(&["wait", "1", "--timeout", "15s", "--json"])
            .await;
        // The worker has chosen a serial, but the CLI has not seen its first answer.
        tokio::time::timeout(SOON, async {
            if !ended_before_read {
                host.report(PROMPT, START, Some(7)).await;
            }
            host.report(PROMPT + 1, NEXT, None).await;
            host.report(PROMPT + 1, NEXT, Some(23)).await;
        })
        .await
        .expect("both ends reach the worker before it replies");
        assert!(wait.try_wait().expect("wait status").is_none());
        resume.send(()).expect("release the first answer");

        let output = host.wait_output(wait, 0).await;
        let document: Value = serde_json::from_slice(&output).expect("one command result");
        let (start, status) = if ended_before_read {
            (NEXT, 23)
        } else {
            (START, 7)
        };
        assert_eq!(
            document,
            serde_json::json!({
                "outcome": "ended",
                "exit_status": status,
                "duration_ms": 4_200,
                "started_at_ms": start,
                "ended_at_ms": start + 4_200
            }),
            "ended before the first worker read: {ended_before_read}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_at_rest_prints_only_status_and_duration_for_the_next_command() {
    let mut host = hosted().await;
    let wait = host.bound_wait(&["wait", "1", "--timeout", "15s"]).await;
    host.report(PROMPT, START, None).await;
    host.report(PROMPT, START, Some(7)).await;
    assert_eq!(
        host.wait_output(wait, 0).await.as_slice(),
        b"ended with status 7 after 4.2 s\n"
    );
}

fn assert_no_end(output: &[u8], outcome: &str) {
    let document: Value = serde_json::from_slice(output).expect("one command result");
    assert_eq!(
        document,
        serde_json::json!({
            "outcome": outcome,
            "exit_status": null,
            "duration_ms": null,
            "started_at_ms": null,
            "ended_at_ms": null
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_reports_no_status_when_the_next_command_starts_before_the_bound_one_ends() {
    let mut host = hosted().await;
    host.report(PROMPT, START, None).await;
    let wait = host
        .bound_wait(&["wait", "1", "--timeout", "15s", "--json"])
        .await;
    host.report(PROMPT + 1, START, None).await;
    host.report(PROMPT, START, Some(7)).await;
    host.report(PROMPT + 1, START, Some(93)).await;
    assert_no_end(&host.wait_output(wait, 12).await, "not_available");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_times_out_without_a_status_when_the_command_keeps_running() {
    let mut host = hosted().await;
    host.report(PROMPT, START, None).await;
    let wait = host
        .bound_wait(&["wait", "1", "--timeout", "3s", "--json"])
        .await;
    assert_no_end(&host.wait_output(wait, 15).await, "timed_out");
}
