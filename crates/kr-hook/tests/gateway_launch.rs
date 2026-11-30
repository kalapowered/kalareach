//! `kr-hook launch` against a backend that runs an application server, with the real worker
//! pieces and a stand-in for the application.
//!
//! This test process plays the root shell, as in the launcher's other suite: it establishes the
//! backend the way a session does, and starts the launcher as its child with the answer's
//! variable. The application is the Codex stand-in (`tests/support/codex-stand-in`), one program
//! that is the server when it is started with `app-server --listen stdio://` and the terminal
//! when it is started with `--remote unix://PATH`, and checks every frame either side writes
//! against the schemas of the release it stands for. The session is a real one, with a journal
//! on disk, so the server is recorded as a root of what it owns. Build the stand-in before a
//! package-scoped run (`cargo build -p kr-codex-stand-in`); a run of the workspace builds it.

#![cfg(unix)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::LIVENESS;
use common::gateway::{COMMAND, Gateway, STUBBORN, directory_of, eventually};
use kr_protocol::identity::ProcessStartIdentity;

/// KR-REQ-12.07, KR-REQ-07.67 and KR-REQ-11.44: a plain launch of a terminal whose package declares
/// a server is served by a gateway: the server is started in a group of its own and recorded as a
/// root of what the session owns before the program runs, the program connects to the socket the
/// launch named and runs its whole session through it, the instance is a gateway's, and when the
/// program ends the server and the instance end with it.
#[test]
fn kr_req_12_07_a_plain_launch_of_a_terminal_with_a_server_is_served_by_a_gateway() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the backend's directory")
        .to_path_buf();
    let record = std::fs::read_to_string(directory.join("launch")).expect("the launch record");
    assert!(
        record.contains(&format!("unix://{}", directory.join("gw.sock").display())),
        "the launch record names the gateway's socket: {record}"
    );

    let mut launched = shell.launch(
        &answer,
        "plain",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    // The program's whole session runs through the gateway: it signs in, starts a turn, is asked
    // to approve a command, and the turn completes.
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    launched.prints("TUI: turn/completed");

    // And this is what it ran through: one server, recorded, in a group of its own, running.
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = servers[0].clone();
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running
    );
    let started = shell.announcement();
    assert_eq!(
        started.instance.mode,
        kr_protocol::broker::IntegrationMode::Gateway
    );

    // The program ends, and the server and the instance end with it.
    let _ = launched.child.kill();
    let _ = launched.ends();
    eventually("the server ended with the program", || {
        kr_ipc::identity::process_state(&server) == kr_ipc::identity::ProcessState::Ended
    });
    let ended = shell.announcement();
    assert!(ended.instance.ended_at.is_present(), "{ended:?}");
}

/// KR-REQ-07.67: closing an attachment ends nothing of a gateway-served session, and the program's
/// exit still ends the whole of it. The session has a real attachment, the one a client holds
/// while it watches. The program is in the middle of its turn, waiting on an approval, when that
/// attachment is closed the way the session's own request closes it. The program is then released
/// and finishes its turn through the same server, which has run throughout, and the instance has
/// stayed registered. Only the program's exit ends the instance and the server.
///
/// The program here is the test's child, not a process in the worker's pseudo-terminal, so the
/// terminal half of the clause is not claimed. Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_07_67_closing_an_attachment_leaves_a_gateway_served_session_running() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("answer");
    let mut launched = shell.launch(
        &answer,
        "attachment",
        &[
            ("STAND_IN", "stay,answer-when-released"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    let instance = shell.announcement().instance.application_instance_id;
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = servers[0].clone();

    // The attachment closes, through the session's own call for it, as a client's request to
    // detach does.
    let detached = shell
        .view
        .runtime
        .session()
        .detach(shell.view.attachment_id, None)
        .expect("the attachment closes");
    shell.view.runtime.flush_input();
    assert_eq!(detached.remaining.get(), 0, "it was the session's only one");

    // Nothing ended: the instance is registered, the server runs, and the program goes on to the
    // end of its turn through that server.
    shell
        .broker
        .binding_state(instance)
        .expect("the instance is still running");
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running
    );
    std::fs::write(&release, b"answer").expect("the program is released");
    launched.prints("TUI: turn/completed");
    shell
        .broker
        .binding_state(instance)
        .expect("the instance ran on after its attachment closed");
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running
    );

    // The program's exit is what ends them.
    let _ = launched.child.kill();
    let _ = launched.ends();
    eventually("the server ended with the program", || {
        kr_ipc::identity::process_state(&server) == kr_ipc::identity::ProcessState::Ended
    });
    eventually("the instance ended with the program", || {
        shell.broker.binding_state(instance).is_err()
    });
}

/// A run of the stand-in that asks two approvals, with the files a test reads and releases it by.
struct TwoApprovals {
    launched: common::gateway::Launched,
    /// The file the terminal waits for before it answers the first approval.
    release: PathBuf,
    /// What the server wrote down about the frames the terminal sent it.
    received: PathBuf,
}

impl TwoApprovals {
    /// The file the terminal waits for before it answers the second approval.
    fn second_release(&self) -> PathBuf {
        let mut name = self.release.as_os_str().to_owned();
        name.push(".second");
        PathBuf::from(name)
    }

    /// How many lines the server wrote about what it started and read that `matching` accepts.
    fn lines(&self, matching: impl Fn(&str) -> bool) -> usize {
        std::fs::read_to_string(&self.received)
            .unwrap_or_default()
            .lines()
            .filter(|line| matching(line))
            .count()
    }

    /// The identifiers of the responses the server has read from the terminal.
    fn responses(&self) -> Vec<String> {
        std::fs::read_to_string(&self.received)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.strip_prefix("response ").map(str::to_owned))
            .collect()
    }
}

/// Launches the stand-in under `variants`, in a session that asks the terminal two approvals.
fn launch_two_approvals(shell: &Gateway, name: &str, variants: &str) -> TwoApprovals {
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join(format!("{name}-answer"));
    let received = shell.placed.host.root().join(format!("{name}-received"));
    let launched = shell.launch(
        &answer,
        name,
        &[
            ("STAND_IN", variants),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
            ("STAND_IN_RECEIVED", received.to_str().expect("a text path")),
        ],
    );
    TwoApprovals {
        launched,
        release,
        received,
    }
}

/// The second approval the server asked, once the broker has recorded it.
fn the_second_approval(shell: &Gateway) -> Option<kr_protocol::gateway::PendingResource> {
    shell
        .broker
        .pending_resources()
        .into_iter()
        .find(|resource| resource.request.upstream.as_str().contains("approval-2"))
}

/// KR-REQ-11.37: a recovery that owes a connection the terminal ended inside the gap finishes.
///
/// The ledger refuses writes in live traffic, so the terminal's answer to the first approval meets
/// a store that fails and the gateway enters `native_only_volatile`. The server then asks a second
/// approval, which is recorded behind the fence and left unanswered, and the terminal ends: its
/// connection and its server go with it. The ledger takes writes again and the service's own
/// storage-recovery pass runs until the gateway is back to normal. A recovery that waited for the
/// ended connection's upstream to say what it held would never finish, and rich work would stay
/// fenced for the session; this one commits the gap with the settlement of the second approval in
/// it, and a launch after it gets rich work.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_37_a_recovery_that_owes_a_connection_the_terminal_ended_in_the_gap_finishes() {
    use kr_protocol::gateway::{GatewayMode, PendingState};

    let shell = Gateway::served();
    let mut run = launch_two_approvals(
        &shell,
        "gap",
        "stay,two-approvals,answer-when-released,leave-second-unanswered",
    );
    run.launched
        .prints("TUI: the server asks for item/commandExecution/requestApproval");
    assert_eq!(shell.broker.mode(), GatewayMode::Normal);
    shell
        .broker
        .refuse_ledger_writes(true)
        .expect("the ledger stops taking writes");
    std::fs::write(&run.release, b"answer").expect("the terminal is released");
    eventually("the second approval is recorded behind the fence", || {
        the_second_approval(&shell).is_some()
    });
    assert_eq!(shell.broker.mode(), GatewayMode::NativeOnlyVolatile);
    let second = the_second_approval(&shell).expect("recorded").resource_id;

    let _ = run.launched.child.kill();
    let _ = run.launched.ends();
    eventually(
        "the end of the connection settled the second approval",
        || {
            shell
                .broker
                .pending(second)
                .is_some_and(|resource| resource.state == PendingState::Cancelled)
        },
    );

    shell
        .broker
        .refuse_ledger_writes(false)
        .expect("the ledger takes writes again");
    shell.recovers_to("the recovery", GatewayMode::Normal);
    assert_eq!(
        shell
            .broker
            .recorded_gaps()
            .expect("the ledger reads")
            .len(),
        1
    );
    let recorded = shell
        .broker
        .recorded(second)
        .expect("the ledger reads")
        .expect("the recovery committed the second approval");
    assert_eq!(recorded.state, PendingState::Cancelled);
    assert_eq!(
        recorded.durability,
        kr_protocol::session::Durability::Volatile,
        "and it says it lived through a gap"
    );
    shell
        .broker
        .require_rich_work()
        .expect("rich work is admitted again");

    // The session goes on: the next launch is served and finishes its turn.
    let again = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut next = shell.launch(
        &again,
        "after",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    next.prints("TUI: turn/completed");
}

/// KR-REQ-11.27: the end of the terminal's connection reconciles what it left, without reissuing.
///
/// The terminal answers the first approval and leaves the second unanswered, and ends. The second
/// approval is cancelled in the ledger and no longer pending in the broker, the session's attached
/// view is told so, a typed answer to it is refused as resolved, and the server read the answer to
/// the first approval once and nothing about the second. The next launch is served by a new
/// server on a new connection.
///
/// Not claimed: a reconnect of the terminal, which does not exist (the pinned terminal exits when
/// its connection drops), and the control daemon's restart. Windows, where no gateway runs.
#[test]
fn kr_req_11_27_an_approval_the_terminal_left_unanswered_is_settled_when_its_connection_ends() {
    use kr_protocol::gateway::PendingState;

    let shell = Gateway::served();
    let mut run = launch_two_approvals(
        &shell,
        "ends",
        "stay,two-approvals,answer-when-released,leave-second-unanswered",
    );
    run.launched
        .prints("TUI: the server asks for item/commandExecution/requestApproval");
    let instance = shell.announcement().instance.application_instance_id;
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = servers[0].clone();
    std::fs::write(&run.release, b"answer").expect("the terminal is released");
    eventually("the second approval is recorded", || {
        the_second_approval(&shell).is_some()
    });
    let second = the_second_approval(&shell).expect("recorded").resource_id;
    assert_eq!(
        the_second_approval(&shell).expect("recorded").state,
        PendingState::Pending
    );

    let _ = run.launched.child.kill();
    let _ = run.launched.ends();
    eventually("the server ended with the terminal", || {
        kr_ipc::identity::process_state(&server) == kr_ipc::identity::ProcessState::Ended
    });
    assert_eq!(
        shell.view_is_told(second, PendingState::Cancelled),
        common::gateway::ViewTold::Resource,
        "the attached view was told the approval is cancelled"
    );
    assert!(
        shell.broker.pending(second).is_none(),
        "the broker no longer holds it as pending"
    );
    assert_eq!(
        shell
            .broker
            .recorded(second)
            .expect("the ledger reads")
            .expect("recorded")
            .state,
        PendingState::Cancelled
    );

    // A person's typed answer to it is refused as resolved, and nothing is carried anywhere.
    let refusal = shell
        .runtime
        .block_on(shell.broker.agent_approval_respond(
            &kr_worker::broker::Caller {
                actor_id: kr_protocol::ids::ActorId::new("device-1").expect("an actor"),
                grant_id: None,
                ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                device_id: None,
            },
            &kr_protocol::agent::AgentApprovalRespondParams {
                target: kr_protocol::agent::AgentMutationTarget {
                    subject: kr_worker::broker::subject(common::session::session(), instance),
                    binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
                },
                resource_id: second,
                option_id: "allow".to_owned(),
            },
            kr_ipc::now_ms(),
        ))
        .expect_err("an ended approval takes no answer");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::QuestionResolved
    );
    assert_eq!(
        run.responses().len(),
        1,
        "the server read one answer, the first approval's, and nothing about the second: {:?}",
        run.responses()
    );

    // The next launch is a new server on a new connection, and it is sent nothing of the old one.
    let again = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut next = shell.launch(
        &again,
        "next",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    next.prints("TUI: turn/completed");
    let servers = shell.servers();
    assert!(
        servers.iter().all(|running| *running != server),
        "the old server is not the new one: {servers:?}"
    );
    assert_eq!(
        run.responses().len(),
        1,
        "and the old run was sent nothing more"
    );
}

/// KR-REQ-11.37: the production recovery reconciles an owed gateway connection that stayed open.
///
/// The same fence as above, but the terminal stays connected with the second approval pending. The
/// service's recovery pass reconciles the open connection from the host's own record, the gateway
/// is back to normal, the second approval is still pending, and the terminal then answers it: it
/// resolves once, and the server read exactly one answer for each approval.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_37_the_recovery_reconciles_an_owed_gateway_connection_that_stayed_open() {
    use kr_protocol::gateway::{GatewayMode, PendingState};

    let shell = Gateway::served();
    let mut run = launch_two_approvals(&shell, "open", "stay,two-approvals,answer-when-released");
    run.launched
        .prints("TUI: the server asks for item/commandExecution/requestApproval");
    shell
        .broker
        .refuse_ledger_writes(true)
        .expect("the ledger stops taking writes");
    std::fs::write(&run.release, b"answer").expect("the terminal is released");
    eventually("the second approval is recorded behind the fence", || {
        the_second_approval(&shell).is_some()
    });
    assert_eq!(shell.broker.mode(), GatewayMode::NativeOnlyVolatile);
    let second = the_second_approval(&shell).expect("recorded").resource_id;

    shell
        .broker
        .refuse_ledger_writes(false)
        .expect("the ledger takes writes again");
    shell.recovers_to("the recovery", GatewayMode::Normal);
    assert_eq!(
        shell.broker.pending(second).expect("still held").state,
        PendingState::Pending,
        "the request the connection still holds stays"
    );

    std::fs::write(run.second_release(), b"answer").expect("the terminal is released again");
    run.launched.prints("TUI: turn/completed");
    eventually("the second approval resolved", || {
        shell
            .broker
            .pending(second)
            .is_some_and(|resource| resource.state == PendingState::Resolved)
    });
    assert_eq!(
        run.responses().len(),
        2,
        "the server read one answer for each approval: {:?}",
        run.responses()
    );
}

/// KR-REQ-11.27: a view that cannot be told in time is told to resynchronise.
///
/// The telling of the session's views is held past its bound, as a view that cannot be reached
/// would hold it, and the terminal ends with an approval unanswered. The cancellation may or may
/// not have reached the view by the bound; the view is told to discard what it held and install
/// the broker's state afresh, which covers it.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_27_a_view_that_cannot_be_told_in_time_is_told_to_resynchronise() {
    let shell = Gateway::served();
    shell.backends.deliver_within(Duration::from_millis(50));
    let held = shell.backends.hold_delivery();
    let mut run = launch_two_approvals(
        &shell,
        "held",
        "stay,two-approvals,answer-when-released,leave-second-unanswered",
    );
    run.launched
        .prints("TUI: the server asks for item/commandExecution/requestApproval");
    std::fs::write(&run.release, b"answer").expect("the terminal is released");
    eventually("the second approval is recorded", || {
        the_second_approval(&shell).is_some()
    });
    let _ = run.launched.child.kill();
    let _ = run.launched.ends();
    shell.view_resynchronises();
    drop(held);
}

/// KR-REQ-11.36: a server that ends under a turn it never answered is not replaced, and the turn is
/// not asked again.
///
/// The terminal asks the server to start a turn, and the server reads the request and never
/// answers it. The server is then ended from outside, by the identity the session recorded for it.
/// The terminal is told as a native client is told of a request that will not be answered, by an
/// error under the identifier it used, and exits. The host's record says the request reached the
/// server, and nothing was sent again: the file the server wrote holds one start and one request
/// to start a turn for the whole run, and no other server is on record when the instance has
/// ended.
///
/// A typed caller's `UPSTREAM_UNAVAILABLE` over a gateway-served instance is not claimed. Not
/// claimed: Windows, where no gateway runs.
///
/// The host's own refusal of a rich answer whose connection ended, `UpstreamUnavailable` and proven
/// unsent, is a separate case in the worker's stream suite; it does not change what this case shows.
#[test]
fn kr_req_11_36_a_server_that_ends_under_an_unanswered_turn_is_not_replaced_or_asked_again() {
    use kr_worker::broker::ClientRequestOutcome;

    let shell = Gateway::served();
    let mut run = launch_two_approvals(&shell, "unanswered", "stay,no-turn-answer");
    let is_the_turn = |line: &str| line.starts_with("request ") && line.ends_with(" turn/start");
    eventually(
        "the server read the terminal's request to start a turn",
        || run.lines(is_the_turn) >= 1,
    );
    let instance = shell.announcement().instance.application_instance_id;
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = servers[0].clone();
    // The server is ended once the session has recorded its command. The command runs in a session
    // of its own, so a server that dies before the record holds it leaves it running.
    eventually("the session recorded what the server started", || {
        !shell.started_by_servers().is_empty()
    });

    let pid = i32::try_from(server.pid.get()).expect("a process identifier");
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).expect("a process identifier"),
        rustix::process::Signal::KILL,
    )
    .expect("the server is ended");

    assert_eq!(
        run.launched.ends().code(),
        Some(1),
        "{}",
        run.launched.printed()
    );
    assert!(
        run.launched
            .printed()
            .contains("Error: the server refused turn/start"),
        "the terminal was answered its request with an error: {}",
        run.launched.printed()
    );
    eventually("the instance ended with the terminal", || {
        shell.broker.binding_state(instance).is_err()
    });
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Ended
    );
    assert!(
        shell.servers().iter().all(|recorded| *recorded == server),
        "no other server is on record: {:?}",
        shell.servers()
    );
    assert_eq!(
        run.lines(|line| line == "server started"),
        1,
        "no second server started"
    );
    assert_eq!(run.lines(is_the_turn), 1, "the request was not sent again");
    let turns: Vec<_> = shell
        .broker
        .client_requests()
        .expect("the ledger reads")
        .into_iter()
        .filter(|intent| intent.method.as_str() == "turn/start")
        .collect();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(
        turns[0].outcome,
        ClientRequestOutcome::Transmitted,
        "the host recorded that the request reached the server, and no more than that"
    );
}

/// KR-REQ-11.32, KR-REQ-12.07, KR-REQ-11.44 and KR-REQ-12.14: only the process the launch
/// registered reaches the gateway, and an upgrade a browser could have sent does not use the
/// admission: another process that speaks a plain upgrade to the socket, while the program has
/// become the terminal and not yet connected, is closed without a word, and the program whose first
/// upgrade is refused for its `Origin` header connects again and runs its whole session. The
/// gateway's socket is bound before the launcher is told of the committed launch, so before the
/// program runs. The part of KR-REQ-12.14 about a browser's origin is the refused first upgrade,
/// which goes through the gateway socket's own accept and the check of its headers; the program
/// that then connects without the header is the control.
#[test]
fn kr_req_11_32_only_the_registered_process_reaches_the_gateway() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let socket = directory_of(&answer).join("gw.sock");
    let release = shell.placed.host.root().join("connect");
    let (arrived, go) = shell.backends.pause_before_confirming();
    let mut launched = shell.launch(
        &answer,
        "second",
        &[
            ("STAND_IN", "origin,retry-plain,wait-to-connect"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    // The launch is committed, and the launcher is not yet told: the socket is bound already.
    shell.at_the_confirmation(arrived);
    drop(
        std::os::unix::net::UnixStream::connect(&socket)
            .expect("the socket is bound before the launcher is told"),
    );
    go.send(()).expect("the launch waits");
    // The launcher has become the terminal, which has not connected: it
    // is the registered process, and it runs the code that was hashed, so what keeps another
    // process out is that it is another process.
    launched.prints("TUI: waiting to connect");
    let mut other = std::os::unix::net::UnixStream::connect(&socket).expect("the socket is bound");
    other
        .set_read_timeout(Some(LIVENESS))
        .expect("a read timeout");
    // Closed without a word: the end of the stream, or, where a stream that is closed with unread
    // bytes resets its peer, a reset at the read, or a broken pipe at the write when the close came
    // first. The read follows a write that failed too, because a reply sent before the close stays
    // readable: a word is a reply, and a held connection is a timeout.
    let ended = |error: &std::io::Error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
        )
    };
    if let Err(error) = std::io::Write::write_all(
        &mut other,
        b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
          Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    ) {
        assert!(ended(&error), "the request could not be written: {error}");
    }
    let mut heard = [0_u8; 16];
    let closed_without_a_word = match std::io::Read::read(&mut other, &mut heard) {
        Ok(read) => read == 0,
        Err(error) => ended(&error),
    };
    assert!(
        closed_without_a_word,
        "another process is closed without a word, though its upgrade is a plain one"
    );
    std::fs::write(&release, b"go").expect("the terminal is released");

    launched.prints("TUI: turn/completed");
    assert!(launched.ends().success());
    // The refusal of a header a browser adds is a 403, which the terminal prints with the upgrade's
    // error: a refusal for another reason (a 400, or none) is not this one.
    assert!(
        launched.printed().contains(
            "did not upgrade: expected HTTP 101 Switching Protocols, got status code 403"
        ),
        "the first upgrade was refused for its Origin header: {}",
        launched.printed()
    );
}

/// KR-REQ-05.09 and KR-REQ-11.32: the program's own socket serves only a program that runs what was
/// hashed. The program as it was hashed connects and runs its whole session; a program whose file
/// was replaced after it was hashed connects and is given no upgrade.
///
/// The second launch is held after it is committed and before the launcher is told, the program's
/// file is replaced by a copy with one byte changed (the server the launch started goes on running
/// the file it started from), and the launcher goes on and becomes the terminal. The process is the
/// registered one, the user is the owner and it is the only connection, so what refuses it is the
/// check of what it executes, which no other case of this route reaches. Not claimed: macOS, where
/// the kernel's record of a program is a code signature that a changed copy cannot keep, and
/// Windows, where no gateway runs.
#[cfg(target_os = "linux")]
#[test]
fn kr_req_05_09_a_program_replaced_after_it_was_hashed_is_not_served_by_the_gateway() {
    // The control, in a session of its own so that nothing it ran is left running when the program
    // is written below: the program as it was hashed is served.
    {
        let shell = Gateway::new();
        let answer = shell
            .establish(&["codex"])
            .expect("a backend is established");
        let mut control = shell.launch(&answer, "control", &[("STAND_IN_COMMAND", COMMAND)]);
        control.prints("TUI: turn/completed");
        assert!(
            control.ends().success(),
            "the program as it was hashed is served: {}",
            control.printed()
        );
    }

    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    // The changed bytes are made before the launch, in a file nothing runs, so the window holds
    // only the replacement itself.
    let mut bytes = std::fs::read(&shell.executable).expect("the program's bytes");
    // The file's last byte, in its section headers, which nothing reads to run it.
    if let Some(last) = bytes.last_mut() {
        *last ^= 0xff;
    }
    let staged = shell.placed.host.root().join("codex.bytes");
    std::fs::write(&staged, &bytes).expect("the changed bytes, staged");
    let (arrived, go) = shell.backends.pause_before_confirming();
    let mut launched = shell.launch(&answer, "written", &[("STAND_IN_COMMAND", COMMAND)]);
    shell.at_the_confirmation(arrived);
    kr_ipc::testing::place_program(&staged, &shell.executable);
    go.send(()).expect("the launch goes on");
    let ended = launched.ends();
    assert!(
        !ended.success(),
        "the program replaced after it was hashed is not served: {}",
        launched.printed()
    );
    assert!(
        launched.printed().contains("did not upgrade"),
        "it is given no upgrade: {}",
        launched.printed()
    );
}

/// KR-REQ-12.07: a launch whose executable no signed record names, or whose server cannot be
/// started, runs the program as typed: it gets no flag, no server is started and nothing of the
/// launch is left published.
#[test]
fn kr_req_12_07_a_launch_that_cannot_have_a_server_runs_the_program_as_typed() {
    for case in ["no record names the executable", "the directory is gone"] {
        let shell = Gateway::with(case != "no record names the executable", "");
        let work = shell.placed.host.root().join("work");
        std::fs::create_dir_all(&work).expect("a working directory");
        let answer = shell
            .establish_in(&["codex"], &work)
            .expect("a backend is established");
        if case == "the directory is gone" {
            std::fs::remove_dir(&work).expect("the directory is removed");
        }
        let registration = PathBuf::from(&answer.environment[0].value);
        let mut launched = shell.launch(&answer, "typed", &[]);
        // Run as typed, the stand-in is started with no arguments and says what it serves.
        let status = launched.ends();
        assert_eq!(status.code(), Some(2), "{case}: {}", launched.said());
        assert!(
            launched.said().contains("serves `app-server"),
            "{case}: it ran with the arguments it was typed with"
        );
        assert!(shell.servers().is_empty(), "{case}: no server was started");
        assert!(
            !registration.exists(),
            "{case}: the registration was taken back"
        );
        assert!(
            shell.broker.live_bindings().is_empty(),
            "{case}: and so was the binding"
        );
    }
}

/// KR-REQ-12.05 and KR-REQ-02.10: a launch of a saved conversation that an execution of the session
/// already holds is not served a second server. The program runs as typed, no server is started
/// for it and nothing of the launch is left published. The conversation a launch names is the first
/// bare word after the command's launching word, and it is held for as long as the execution lives.
///
/// Controls: a launch of another conversation is served, and so is a launch of the first
/// conversation again once the execution that held it has ended. The session here holds no claim
/// on the host, so the conversation is free as soon as the instance ends; with the host's claims
/// it stays held until the server is retired, and another session is refused, in the case that
/// follows the next one. Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_12_05_a_launch_of_a_saved_conversation_the_session_already_holds_runs_as_typed() {
    let shell = answering();
    let held = |saved: &'static str| {
        [
            ("STAND_IN", "stay"),
            ("STAND_IN_SAVED", saved),
            ("STAND_IN_COMMAND", COMMAND),
        ]
    };
    let first = shell
        .establish(&["codex", "resume", "thread-9"])
        .expect("a backend is established");
    let mut running =
        shell.launch_typed(&first, "first", &held("thread-9"), &["resume", "thread-9"]);
    running.prints("TUI: a turn is running");
    let owner = shell
        .broker
        .conversation_owner("thread-9")
        .expect("the launch holds the conversation it resumed");
    assert_eq!(shell.servers().len(), 1);

    // The same conversation again, while the first execution lives.
    let second = shell
        .establish(&["codex", "resume", "thread-9"])
        .expect("a backend is established");
    let registration = PathBuf::from(&second.environment[0].value);
    let mut again =
        shell.launch_typed(&second, "again", &held("thread-9"), &["resume", "thread-9"]);
    eventually("the second launch ran as typed or was served", || {
        again.child.try_wait().ok().flatten().is_some()
            || again.printed().contains("TUI: a turn is running")
    });
    assert!(
        !again.printed().contains("TUI:"),
        "the second launch was served a server: {}",
        again.printed()
    );
    let status = again.ends();
    assert_eq!(status.code(), Some(2), "{}", again.said());
    assert!(
        again.said().contains("serves `app-server"),
        "it ran with the arguments it was typed with"
    );
    assert_eq!(shell.servers().len(), 1, "no second server was started");
    assert!(!registration.exists(), "the registration was taken back");
    assert_eq!(
        shell.broker.live_bindings().len(),
        1,
        "and so was the binding"
    );
    assert_eq!(shell.broker.conversation_owner("thread-9"), Some(owner));
    assert!(
        shell
            .last_launch_failure()
            .is_some_and(|why| why.contains(&owner.to_string())),
        "the refused launch names the execution that holds the conversation: {:?}",
        shell.last_launch_failure()
    );

    // Control: another conversation is served.
    let other = shell
        .establish(&["codex", "resume", "thread-8"])
        .expect("a backend is established");
    let mut served =
        shell.launch_typed(&other, "other", &held("thread-8"), &["resume", "thread-8"]);
    served.prints("TUI: a turn is running");
    assert_eq!(shell.servers().len(), 2);

    // Control: the first conversation is free once the execution that held it has ended.
    let _ = running.child.kill();
    let _ = running.ends();
    eventually("the conversation is free again", || {
        shell.broker.conversation_owner("thread-9").is_none()
    });
    let third = shell
        .establish(&["codex", "resume", "thread-9"])
        .expect("a backend is established");
    let mut resumed =
        shell.launch_typed(&third, "third", &held("thread-9"), &["resume", "thread-9"]);
    resumed.prints("TUI: a turn is running");
    assert!(shell.broker.conversation_owner("thread-9").is_some());
}

/// KR-REQ-12.05 and KR-REQ-02.10: a saved conversation a session runs against is not launched
/// against by another session, and the claim lasts until the server that runs against it is gone:
/// the program's end, and the instance's with it, is not that. The first session's server ignores
/// the end of its input and a terminate, so it runs on for the whole of its retirement after the
/// program was killed; the second session's launch of the conversation runs as typed throughout,
/// and is served once the server has ended.
///
/// The wait is for the server to be seen running at both ends of the refusal, which is no
/// measure of time. Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_12_05_a_conversation_stays_held_until_the_server_that_runs_against_it_is_gone() {
    let claims = kr_ipc::testing::TempHost::create();
    let shape = kr_worker::broker::connectors::fixture::Shape::codex_backend_answering();
    let (first, second) = (
        Gateway::claiming(&shape, claims.root()),
        Gateway::claiming(&shape, claims.root()),
    );
    let stubborn = [
        ("STAND_IN", "stay,ignore-eof,ignore-term"),
        ("STAND_IN_SAVED", "thread-9"),
        ("STAND_IN_COMMAND", STUBBORN),
    ];
    let answer = first
        .establish(&["codex", "resume", "thread-9"])
        .expect("a backend is established");
    let mut running = first.launch_typed(&answer, "first", &stubborn, &["resume", "thread-9"]);
    running.prints("TUI: a turn is running");
    let server = first.servers().remove(0);

    // Another session, while the first lives: the program runs as typed.
    let claimed = kr_worker::broker::host_claims::HostClaims::new(
        &kr_ipc::paths::HostPaths::new(claims.root().join("run"), claims.root().join("state"))
            .expect("the roots the sessions share"),
    );
    let refused = |name: &str| {
        let answer = second
            .establish(&["codex", "resume", "thread-9"])
            .expect("a backend is established");
        let mut again = second.launch_typed(
            &answer,
            name,
            &[("STAND_IN", "stay"), ("STAND_IN_SAVED", "thread-9")],
            &["resume", "thread-9"],
        );
        eventually("the launch ran as typed or was served", || {
            again.child.try_wait().ok().flatten().is_some()
                || again.printed().contains("TUI: a turn is running")
        });
        let served = again.printed().contains("TUI:");
        let _ = again.child.kill();
        let _ = again.ends();
        // The reason the worker kept for refusing the launch.
        let held = second
            .last_launch_failure()
            .is_some_and(|why| why.contains("still held"));
        (served, second.servers().len(), held)
    };
    assert_eq!(
        refused("alive"),
        (false, 0, true),
        "a second session is not served, because the conversation is held"
    );

    // The first program ends, and its instance with it. The server is still being retired.
    let _ = running.child.kill();
    let _ = running.ends();
    eventually("the first session's instance ended", || {
        first.broker.conversation_owner("thread-9").is_none()
    });
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running,
        "the server is still running when the instance has ended"
    );
    assert_eq!(
        refused("retiring"),
        (false, 0, true),
        "the conversation is held while the server that ran against it runs"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running,
        "and the server ran throughout the refusal"
    );

    // The server is gone: the conversation is free. The server's end is the first part of its
    // retirement, which goes on to end what it started, so what is waited for is the claim
    // itself, taken and let go of.
    eventually("the server has ended", || {
        kr_ipc::identity::process_state(&server) == kr_ipc::identity::ProcessState::Ended
    });
    eventually("the conversation is free", || {
        match claimed.take("thread-9") {
            Ok(_) => true,
            Err(kr_worker::broker::host_claims::ClaimRefusal::Held) => false,
            Err(unusable) => panic!("the claim cannot be asked about: {unusable:?}"),
        }
    });
    let answer = second
        .establish(&["codex", "resume", "thread-9"])
        .expect("a backend is established");
    let mut served = second.launch_typed(
        &answer,
        "free",
        &[
            ("STAND_IN", "stay"),
            ("STAND_IN_SAVED", "thread-9"),
            ("STAND_IN_COMMAND", COMMAND),
        ],
        &["resume", "thread-9"],
    );
    served.prints("TUI: a turn is running");
    assert_eq!(second.servers().len(), 1);
}

/// KR-REQ-12.05: a conversation resumed by a name stays held under that name for as long as its
/// execution lives, after the stream has named the thread the name stands for, and the thread's
/// identifier is held too: a second launch of either runs as typed.
#[test]
fn kr_req_12_05_a_name_a_launch_resumed_by_is_held_after_the_stream_names_the_thread() {
    let shell = answering();
    let saved = "my-work=thread-7";
    let held = [
        ("STAND_IN", "stay"),
        ("STAND_IN_SAVED", saved),
        ("STAND_IN_COMMAND", COMMAND),
    ];
    let first = shell
        .establish(&["codex", "resume", "my-work"])
        .expect("a backend is established");
    let mut running = shell.launch_typed(&first, "first", &held, &["resume", "my-work"]);
    running.prints("TUI: a turn is running");
    // The stream named the thread the name stands for: it is held by its identifier, and the name
    // the launch used is held still.
    eventually("the stream's thread is held", || {
        shell.broker.conversation_owner("thread-7").is_some()
    });
    let owner = shell.broker.conversation_owner("thread-7").expect("held");
    assert_eq!(shell.broker.conversation_owner("my-work"), Some(owner));
    for (name, word) in [("by-name", "my-work"), ("by-id", "thread-7")] {
        let answer = shell
            .establish(&["codex", "resume", word])
            .expect("a backend is established");
        let mut again = shell.launch_typed(&answer, name, &held, &["resume", word]);
        eventually("the launch ran as typed or was served", || {
            again.child.try_wait().ok().flatten().is_some()
                || again.printed().contains("TUI: a turn is running")
        });
        assert!(
            !again.printed().contains("TUI:"),
            "{name}: the launch was served a server: {}",
            again.printed()
        );
        assert_eq!(again.ends().code(), Some(2), "{name}: {}", again.said());
        assert_eq!(shell.servers().len(), 1, "{name}: no second server");
    }
}

/// KR-REQ-11.35: a connector whose table declares no tested volatile forwarding mode is served no
/// gateway: the program runs as typed, no server is started, and nothing of the launch is left
/// published. Control: the same package declaring the mode is served, as the cases around this one
/// show.
///
/// Section 11: such a connector cannot be advertised as a resilient managed gateway, and its
/// unchanged terminal integration remains the supported path. Not claimed: Windows, where no
/// gateway runs.
#[test]
fn kr_req_11_35_a_connector_without_a_tested_volatile_forwarding_mode_runs_the_program_as_typed() {
    let shell = Gateway::shaped(
        true,
        "",
        common::gateway::Ledger::Memory,
        &kr_worker::broker::connectors::fixture::Shape {
            volatile_forwarding: false,
            ..kr_worker::broker::connectors::fixture::Shape::codex_backend()
        },
    );
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let mut launched = shell.launch(&answer, "typed", &[]);
    // Run as typed, the stand-in is started with no arguments and says what it serves.
    let status = launched.ends();
    assert_eq!(status.code(), Some(2), "{}", launched.said());
    assert!(
        launched.said().contains("serves `app-server"),
        "it ran with the arguments it was typed with"
    );
    assert!(shell.servers().is_empty(), "no server was started");
    assert!(!registration.exists(), "the registration was taken back");
    assert!(
        shell.broker.live_bindings().is_empty(),
        "and so was the binding"
    );
}

/// KR-REQ-12.07: a launcher whose environment a backend cannot be shown, because it holds more
/// than a backend takes or a variable that is not text, runs the program as typed, and no server
/// is started for it.
#[test]
fn kr_req_12_07_an_environment_that_cannot_be_presented_runs_the_program_as_typed() {
    use std::os::unix::ffi::OsStrExt as _;

    let filler: Vec<(String, String)> = (0..40)
        .map(|number| (format!("KR_FILLER_{number}"), "x".repeat(8000)))
        .collect();
    let oversize: Vec<(&std::ffi::OsStr, &std::ffi::OsStr)> = filler
        .iter()
        .map(|(variable, value)| (variable.as_ref(), value.as_ref()))
        .collect();
    let not_text = [(
        std::ffi::OsStr::new("KR_NOT_TEXT"),
        std::ffi::OsStr::from_bytes(b"\xff\xfe"),
    )];
    for (case, own) in [
        ("more than a backend takes", &oversize[..]),
        ("a variable that is not text", &not_text[..]),
    ] {
        let shell = Gateway::new();
        let answer = shell
            .establish(&["codex"])
            .expect("a backend is established");
        let mut launched = shell.launch_with(&answer, "environment", own);
        let status = launched.ends();
        assert_eq!(status.code(), Some(2), "{case}: {}", launched.said());
        assert!(
            launched.said().contains("serves `app-server"),
            "{case}: it ran with the arguments it was typed with"
        );
        assert!(shell.servers().is_empty(), "{case}: no server was started");
    }
}

/// KR-REQ-12.07: a launch the backend does not admit after its credential authenticated says why.
/// The launcher presents the credential it was given and an argument vector that is not the one the
/// backend answered; the launcher's own line carries the backend's reason, the backend's record
/// holds the same words, and the program runs as typed.
#[test]
fn kr_req_12_07_a_launch_refused_after_its_credential_authenticated_says_why() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch_typed(&answer, "a-wrong-vector", &[], &["a-word-not-answered"]);
    let status = launched.ends();
    let said = launched.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the backend did not admit this launch (the argument vector presented is not the one \
             this backend answered), so the program runs as typed"
        ),
        "{said}"
    );
    assert!(
        !said.contains("the backend refused it"),
        "the launcher is told a reason and does not guess one: {said}"
    );
    assert_eq!(
        shell.last_launch_failure().as_deref(),
        Some("the argument vector presented is not the one this backend answered"),
        "the backend's record says why"
    );
    assert!(shell.servers().is_empty(), "no server was started");
}

/// KR-REQ-12.07 and KR-REQ-11.22: a presentation whose credential does not authenticate is told
/// nothing and leaves nothing in the backend's record, so a forger learns no reason, and cannot
/// replace the reason of a real launch. The launcher is given a credential that is not the
/// backend's; its own line says only that the backend refused it. For KR-REQ-11.22 the case
/// reaches one clause: the backend binds a launch only by its own credential. A credential that is
/// not the backend's is refused, and no component or plugin takes part. It does not show the source
/// frames the broker holds, nor how a credential is kept in memory.
#[test]
fn kr_req_12_07_a_launch_whose_credential_does_not_authenticate_is_told_no_reason() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    // Not the backend's credential, and also a wrong argument vector: the vector is a reason the
    // backend would give an authenticated launcher, so a reason said here would be said to a forger.
    let credential = directory_of(&answer).join("credential");
    std::fs::write(&credential, "ab".repeat(32)).expect("a credential that is not the backend's");
    let mut launched = shell.launch_typed(&answer, "a-forged-credential", &[], &["a-word"]);
    let status = launched.ends();
    let said = launched.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the backend did not admit this launch (the backend refused it), so the program runs \
             as typed"
        ),
        "{said}"
    );
    assert!(
        !said.contains("argument vector") && !said.contains("credential"),
        "no reason reached the forger: {said}"
    );
    assert_eq!(
        shell.last_launch_failure(),
        None,
        "a forged presentation leaves nothing in the backend's record"
    );
}

/// KR-REQ-12.07: a second launcher that holds the credential of a backend a launch has already
/// claimed is told the backend is not waiting for a launch, and the launch that holds the backend
/// goes on.
#[test]
fn kr_req_12_07_a_second_launch_of_a_claimed_backend_is_told_why() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut first = shell.launch(
        &answer,
        "the-first",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    first.prints("TUI: turn/completed");
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = servers[0].clone();
    let registration = PathBuf::from(&answer.environment[0].value);
    assert!(registration.exists(), "the first launch is registered");
    let mut second = shell.launch(&answer, "the-second", &[]);
    let status = second.ends();
    let said = second.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the backend did not admit this launch (this backend is not waiting for a launch), \
             so the program runs as typed"
        ),
        "{said}"
    );
    assert_eq!(
        shell.last_launch_failure().as_deref(),
        Some("this backend is not waiting for a launch"),
        "the backend's record says why"
    );
    assert!(
        registration.exists(),
        "the first launch is still registered: {said}"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&server),
        kr_ipc::identity::ProcessState::Running,
        "the first launch's server runs on"
    );
    let _ = first.child.kill();
    let _ = first.ends();
}

/// KR-REQ-12.07: a step of the admission that fails after the backend is claimed, here the
/// publication of the registration, is told to the launcher and kept in the backend's record, and
/// the program runs as typed.
#[test]
fn kr_req_12_07_a_registration_that_cannot_be_published_is_told_to_the_launcher() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    // A directory where the registration is to be written.
    std::fs::create_dir(&answer.environment[0].value)
        .expect("a directory where the registration belongs");
    let mut launched = shell.launch(&answer, "no-registration", &[]);
    let status = launched.ends();
    let said = launched.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains(
            "the backend did not admit this launch (the broker ledger is unavailable: could not \
             write the registration"
        ),
        "{said}"
    );
    assert!(
        said.contains("so the program runs as typed"),
        "the program ran as typed: {said}"
    );
    let recorded = shell.last_launch_failure();
    assert!(
        recorded.as_deref().is_some_and(|text| {
            text.starts_with("the broker ledger is unavailable: could not write the registration")
        }),
        "the backend's record says why: {recorded:?}"
    );
    assert!(shell.servers().is_empty(), "no server was started");
}

/// KR-REQ-07.60 and KR-REQ-12.07: a server whose record cannot be written is not left running: a
/// daemon could not stop it after this worker, so the launch is given back and the program runs as
/// typed.
#[test]
fn kr_req_07_60_a_server_whose_record_cannot_be_written_is_not_left_running() {
    let shell = Gateway::new();
    shell.view.runtime.session().refuse_owned_writes();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(&answer, "unrecorded", &[]);
    let status = launched.ends();
    assert_eq!(status.code(), Some(2), "{}", launched.said());
    assert!(
        launched.said().contains("serves `app-server"),
        "the program ran with the arguments it was typed with"
    );
    // The server was started and recorded in memory before the record was found unwritten; it is
    // ended, and then forgotten.
    eventually("no server is left running", || {
        shell.servers().iter().all(|server| {
            kr_ipc::identity::process_state(server) == kr_ipc::identity::ProcessState::Ended
        })
    });
}

/// KR-REQ-12.07: a gateway that cannot bind its socket tells the launcher where and why, from the
/// evidence the bind gave, and the backend's record keeps the same words; the program runs as typed,
/// its server is ended, and the file that stood where the socket belongs is left as it was.
///
/// The bind is the last step of a start that has the worker's own window to itself, counted from its
/// read of the launcher's "going", so a start that uses that window up leaves no time to write the
/// refusal; this case fails then, by its own words. The launcher counts from before it wrote
/// "going", so it can have stopped waiting first, and the worker's own window cannot promise that
/// the launcher still waits: this case requires that the refusal reached the launcher before its
/// deadline, and the worker's local write bound is held by the paused-clock case of its library.
#[test]
fn kr_req_12_07_a_gateway_that_cannot_bind_tells_the_launcher_why() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let socket = directory_of(&answer).join("gw.sock");
    std::fs::write(&socket, b"").expect("a file where the gateway's socket belongs");
    let mut launched = shell.launch(&answer, "a-file-at-the-socket", &[]);
    let status = launched.ends();
    let said = launched.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains("the backend did not commit this launch (the gateway could not listen on /"),
        "{said}"
    );
    assert!(
        said.contains(
            "gw.sock: it holds a file, which kr did not make; a command line you run after this \
             one gets a new folder for its gateway, so run the command again), so the program \
             runs as typed"
        ),
        "{said}"
    );
    assert!(
        said.contains("serves `app-server"),
        "it ran with the arguments it was typed with: {said}"
    );
    let recorded = shell.last_launch_failure();
    assert!(
        recorded.as_deref().is_some_and(|text| {
            text.starts_with("the gateway could not listen on /")
                && text.contains("gw.sock: it holds a file")
        }),
        "the backend's record says why: {recorded:?}"
    );
    eventually("no server is left running", || {
        shell.servers().iter().all(|server| {
            kr_ipc::identity::process_state(server) == kr_ipc::identity::ProcessState::Ended
        })
    });
}

/// KR-REQ-12.07: a backend whose bind of the gateway's socket failed leaves what stands there alone
/// through the launch's rollback and through its retirement: a file, and another program's live
/// listener, which still accepts afterwards. The line ends with the next establish of the session,
/// which retires the backend the failed launch gave back. (A session's close takes its whole
/// private folder; what the backend's own endpoint removes when it ends is held by the worker's
/// endpoint cases.)
#[test]
fn kr_req_12_07_a_backend_whose_bind_failed_leaves_what_stands_at_gw_sock() {
    for (case, other_listener) in [("a file", false), ("another listener", true)] {
        let shell = Gateway::new();
        let answer = shell
            .establish(&["codex"])
            .expect("a backend is established");
        let directory = directory_of(&answer);
        let socket = directory.join("gw.sock");
        let listener = if other_listener {
            Some(std::os::unix::net::UnixListener::bind(&socket).expect("another listener"))
        } else {
            std::fs::write(&socket, b"").expect("a file where the socket belongs");
            None
        };
        let mut launched = shell.launch(&answer, "left-alone", &[]);
        let status = launched.ends();
        assert_eq!(status.code(), Some(2), "{case}: {}", launched.said());
        // The launch is given back with its server ended, as the cases above wait for.
        eventually("the launch's server ended", || {
            shell.servers().iter().all(|server| {
                kr_ipc::identity::process_state(server) == kr_ipc::identity::ProcessState::Ended
            })
        });
        assert!(
            shell.last_launch_failure().is_some(),
            "{case}: the failed launch was recorded"
        );
        // The next line of the session ends this one, and the backend the launch gave back is
        // retired: its directory's files go, and a socket it did not make stays.
        let old_line = shell.generation.load(std::sync::atomic::Ordering::SeqCst) - 1;
        let _next = shell
            .establish(&["codex"])
            .expect("the next line's backend is established");
        // A launcher that stopped on the refusal can be ahead of the rollback, which then retires
        // the backend itself: the record goes first, and ending the old line once more returns
        // after the retirement that is left.
        eventually("the first backend's record was removed", || {
            !directory.join("launch").exists()
        });
        shell
            .backends
            .line_ended(kr_protocol::root::PromptGeneration::new(old_line));
        let left = std::fs::symlink_metadata(&socket);
        assert!(
            left.is_ok(),
            "{case}: what stood there still stands after the retirement"
        );
        let left = left.expect("what stood there");
        if listener.is_some() {
            assert!(
                std::os::unix::fs::FileTypeExt::is_socket(&left.file_type()),
                "{case}: the other listener's socket stands"
            );
            assert!(
                std::os::unix::net::UnixStream::connect(&socket).is_ok(),
                "{case}: and still takes a connection"
            );
        } else {
            assert!(left.is_file(), "{case}: the file stands");
        }
        drop(listener);
    }
}

/// KR-REQ-12.07: a backend that is retired after a launch removes the sockets its own binds made,
/// the bridge's and the gateway's, and leaves a socket that replaced either of them: another
/// program's listener at the same path still takes a connection.
#[test]
fn kr_req_12_07_a_retired_backend_removes_its_own_sockets_and_leaves_what_replaced_them() {
    let replace = |path: &std::path::Path| {
        std::fs::remove_file(path).expect("the socket the backend made goes");
        std::os::unix::net::UnixListener::bind(path).expect("another listener takes the path")
    };
    for replaced in [false, true] {
        let shell = Gateway::new();
        let answer = shell
            .establish(&["codex"])
            .expect("a backend is established");
        let directory = directory_of(&answer);
        let gateway = directory.join("gw.sock");
        // The backend's bridge socket is the other socket in its folder: the answer's own variable
        // names the registration, not the socket.
        let bridge = std::fs::read_dir(&directory)
            .expect("the backend's folder")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| {
                path != &gateway
                    && std::fs::symlink_metadata(path).is_ok_and(|found| {
                        std::os::unix::fs::FileTypeExt::is_socket(&found.file_type())
                    })
            })
            .expect("the backend's bridge socket");
        let mut launched = shell.launch(
            &answer,
            "retired",
            &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
        );
        launched.prints("TUI: turn/completed");
        let started = shell.announcement();
        assert!(!started.instance.ended_at.is_present(), "{started:?}");
        assert!(
            std::fs::symlink_metadata(&bridge).is_ok()
                && std::fs::symlink_metadata(&gateway).is_ok(),
            "the backend's two sockets are there: {} and {}",
            bridge.display(),
            gateway.display()
        );
        let others = replaced.then(|| (replace(&bridge), replace(&gateway)));
        // The program ends, and the instance and the backend end with it.
        let _ = launched.child.kill();
        let _ = launched.ends();
        // The supervision retires the backend, files and sockets, before it announces the
        // instance ended: the sockets are read after that announcement and not before.
        let ended = shell.announcement();
        assert!(
            ended.instance.ended_at.is_present()
                && ended.instance.application_instance_id
                    == started.instance.application_instance_id,
            "{ended:?}"
        );
        assert!(
            !directory.join("launch").exists(),
            "the backend was retired: {ended:?}"
        );
        if others.is_some() {
            assert!(
                std::os::unix::net::UnixStream::connect(&gateway).is_ok(),
                "a listener that replaced the gateway's socket still takes a connection"
            );
            assert!(
                std::os::unix::net::UnixStream::connect(&bridge).is_ok(),
                "a listener that replaced the bridge's socket still takes a connection"
            );
        } else {
            assert!(
                !gateway.exists() && !bridge.exists(),
                "the sockets the backend made went with it"
            );
        }
        drop(others);
    }
}

/// KR-REQ-12.07: a gateway that did not start for a reason that is not a bind says the gateway did
/// not start, and not that it could not listen.
#[test]
fn kr_req_12_07_a_gateway_that_fails_after_its_server_started_says_it_did_not_start() {
    let shell = Gateway::new();
    shell.view.runtime.session().refuse_owned_writes();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(&answer, "unrecorded-and-told", &[]);
    let status = launched.ends();
    let said = launched.said();
    assert_eq!(status.code(), Some(2), "{said}");
    assert!(
        said.contains("the backend did not commit this launch (the gateway did not start: "),
        "{said}"
    );
    assert!(!said.contains("could not listen"), "{said}");
    assert!(
        shell
            .last_launch_failure()
            .is_some_and(|recorded| recorded.starts_with("the gateway did not start: ")),
        "{:?}",
        shell.last_launch_failure()
    );
}

/// KR-REQ-12.13, KR-REQ-11.27 and KR-REQ-11.33: an approval the server asks the terminal for is an
/// opaque pending resource of the program's instance before the terminal answers it, and the
/// terminal's answer resolves it once, whether the server's request carries an identifier of its
/// own or the one the terminal's request to start a turn carries.
#[test]
fn kr_req_12_13_an_approval_is_a_pending_resource_before_the_terminal_answers_and_resolved_once() {
    for (case, variants) in [
        ("its own identifier", "stay,answer-when-released"),
        (
            "the identifier of the terminal's own request",
            "stay,answer-when-released,colliding-ids",
        ),
    ] {
        let shell = Gateway::new();
        let answer = shell
            .establish(&["codex"])
            .expect("a backend is established");
        let release = shell.placed.host.root().join("answer");
        let mut launched = shell.launch(
            &answer,
            "approval",
            &[
                ("STAND_IN", variants),
                ("STAND_IN_COMMAND", COMMAND),
                ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
            ],
        );
        launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
        let instance = shell.announcement().instance.application_instance_id;
        // The terminal has read the request and not answered it: the broker holds it already, as a
        // request it does not interpret.
        let pending = shell.broker.pending_resources();
        assert_eq!(pending.len(), 1, "{case}: {pending:?}");
        let resource = pending[0].clone();
        assert_eq!(resource.application_instance_id, instance, "{case}");
        assert_eq!(resource.state, kr_protocol::gateway::PendingState::Pending);
        assert!(!resource.interpretation_verified, "{case}: opaque");
        assert_eq!(
            resource.method.as_str(),
            "item/commandExecution/requestApproval"
        );

        std::fs::write(&release, b"answer").expect("the terminal is released");
        launched.prints("TUI: turn/completed");
        eventually(&format!("{case}: the answer resolved the resource"), || {
            shell
                .broker
                .pending(resource.resource_id)
                .is_some_and(|held| held.state == kr_protocol::gateway::PendingState::Resolved)
        });
        assert_eq!(
            shell.broker.pending_resources().len(),
            1,
            "{case}: one request, one resource"
        );
    }
}

/// A session whose package answers an approval as a response and reads the stream.
fn answering() -> Gateway {
    Gateway::shaped(
        true,
        "",
        common::gateway::Ledger::Memory,
        &kr_worker::broker::connectors::fixture::Shape::codex_backend_answering(),
    )
}

/// KR-REQ-12.06: the terminal behind a gateway starts a thread and a turn, and the instance's
/// binding is what the server's own messages say: the thread its reply named, the turn it started,
/// and no turn once the turn ended. Rich mutations are not suspended for an unread thread.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_12_06_the_binding_of_a_gateway_served_terminal_is_what_the_servers_messages_say() {
    let shell = answering();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("answer");
    let mut launched = shell.launch(
        &answer,
        "binding",
        &[
            ("STAND_IN", "stay,answer-when-released"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    let instance = shell.announcement().instance.application_instance_id;
    // The terminal started a thread and a turn, and has not answered: the binding names both, from
    // the replies and notifications the gateway carried, and nothing waits.
    eventually("the binding names the turn", || {
        shell
            .broker
            .binding_state(instance)
            .is_ok_and(|state| state.turn_id.0.is_some())
    });
    let state = shell.broker.binding_state(instance).expect("the instance");
    assert_eq!(
        state.thread_id.0.map(|thread| thread.to_string()),
        Some("thread-1".to_owned())
    );
    assert_eq!(
        state.turn_id.0.map(|turn| turn.to_string()),
        Some("turn-1".to_owned())
    );
    assert!(
        !state.rich_mutations_suspended,
        "{:?}",
        state.suspension_reason
    );

    // The terminal answers; the turn ends, and the binding keeps its thread and names no turn.
    std::fs::write(&release, b"answer").expect("the terminal is released");
    launched.prints("TUI: turn/completed");
    eventually("the turn ended", || {
        shell
            .broker
            .binding_state(instance)
            .is_ok_and(|state| state.turn_id.0.is_none())
    });
    let state = shell.broker.binding_state(instance).expect("the instance");
    assert!(state.thread_id.0.is_some());
    assert!(!state.rich_mutations_suspended);
}

/// KR-REQ-11.17, the launch profile and the schema through the gateway: the records the gateway's
/// writer makes for a launched terminal name the profile the instance was launched under, and the
/// table the launch pinned for the instance is the one for the version a signed record gives the
/// server's digest. The gateway's records name no schema; it takes its schema through that table.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_17_a_gateway_served_terminals_records_name_the_profile_and_table_it_was_launched_with()
{
    let shell = answering();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("answer");
    let mut launched = shell.launch(
        &answer,
        "evidence",
        &[
            ("STAND_IN", "stay,answer-when-released"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    let instance = shell.announcement().instance.application_instance_id;
    let capability = kr_protocol::ids::CapabilityId::new("agent.approval").expect("valid");
    eventually("the gateway's writer has recorded evidence", || {
        shell
            .broker
            .capabilities(instance)
            .record(&capability)
            .is_some()
    });
    let record = shell
        .broker
        .capabilities(instance)
        .record(&capability)
        .cloned()
        .expect("the evidence is held");
    let profile = shell
        .broker
        .profile_of(instance)
        .expect("the instance's launch profile is held");
    assert_eq!(
        record.identity.profile_id.0.as_ref(),
        Some(&profile.profile_id),
        "the record names the profile the instance was launched under"
    );
    let plugin = record
        .identity
        .plugin_id
        .0
        .clone()
        .expect("the record names the package");
    let pinned = shell
        .broker
        .pinned_table(instance, &plugin)
        .expect("the launch pinned the connector's table for the instance");
    assert_eq!(
        pinned.table.upstream_protocol_version,
        kr_worker::broker::connectors::fixture::GATEWAY_QUALIFIED_VERSION,
        "the table is the one for the version a signed record gives the server's digest"
    );

    std::fs::write(&release, b"answer").expect("the terminal is released");
    launched.prints("TUI: turn/completed");
}

/// KR-REQ-11.30: a method the terminal sends that the package's table does not list suspends rich
/// mutations, and the suspension lifts when the terminal's next selection has named the thread, the
/// binding naming it. The terminal's first request here, which asks the server who the account is,
/// is the method the table leaves out.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_30_a_method_the_table_does_not_list_suspends_rich_mutations_until_a_selection_names_the_thread()
 {
    let shape = kr_worker::broker::connectors::fixture::Shape::codex_backend_answering();
    let mut table: serde_json::Value = serde_json::from_str(
        &kr_worker::broker::connectors::fixture::gateway_connector_json_answering(
            "kalareach/codex",
            true,
        ),
    )
    .expect("the fixture's table is JSON");
    for list in ["routes", "methods"] {
        table[list]
            .as_array_mut()
            .expect("a list")
            .retain(|entry| entry["method"] != "account.read");
    }
    let shell = Gateway::shaped_with(
        true,
        "",
        common::gateway::Ledger::Memory,
        &shape,
        Some(serde_json::to_string_pretty(&table).expect("a table encodes")),
    );
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("go");
    let mut launched = shell.launch(
        &answer,
        "unlisted",
        &[
            ("STAND_IN", "stay,hold-before-thread,leave-unanswered"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: holding before the thread starts");
    let instance = shell.announcement().instance.application_instance_id;
    // The server has answered what the terminal asked about the account, which the table does not
    // list, and no thread is named: rich mutations wait, for the method the table does not list.
    let state = shell.broker.binding_state(instance).expect("the instance");
    assert!(state.rich_mutations_suspended);
    assert!(
        state
            .suspension_reason
            .0
            .as_deref()
            .is_some_and(|reason| reason.contains("not classified")),
        "{:?}",
        state.suspension_reason
    );
    assert!(state.thread_id.0.is_none());
    // The terminal selects a thread, and the server's reply names it: both reasons end together,
    // the binding naming the thread.
    let mut thread_release = release.clone().into_os_string();
    thread_release.push(".thread");
    std::fs::write(&thread_release, b"go").expect("the terminal is released");
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    eventually("the binding names the thread and nothing waits", || {
        shell
            .broker
            .binding_state(instance)
            .is_ok_and(|state| state.thread_id.0.is_some() && !state.rich_mutations_suspended)
    });
}

/// KR-REQ-11.33: an approval the server asks a gateway-served terminal is interpreted under the
/// package's trust, and a rich answer to it, with the terminal not answering, reaches the server
/// once, in the shape the pinned release reads, with the value the table maps the decision to.
/// The server's word that the request was answered reaches the terminal, and the resource is
/// resolved.
///
/// Not claimed: Windows, where no gateway runs.
#[test]
fn kr_req_11_33_a_rich_answer_to_an_approval_a_gateway_served_terminal_was_asked_reaches_the_server_once()
 {
    use kr_protocol::agent::{AgentApprovalRespondParams, AgentMutationTarget};
    use kr_protocol::gateway::PendingState;
    use kr_protocol::ids::ActorId;

    let shell = answering();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let received = shell.placed.host.root().join("rich-received");
    let mut launched = shell.launch(
        &answer,
        "rich",
        &[
            ("STAND_IN", "stay,leave-unanswered"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RECEIVED", received.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    let instance = shell.announcement().instance.application_instance_id;
    eventually("the request is interpreted", || {
        shell
            .broker
            .pending_resources()
            .first()
            .is_some_and(|resource| resource.interpretation_verified)
    });
    let resource = shell.broker.pending_resources()[0].clone();
    assert_eq!(resource.state, PendingState::Pending);
    let offered = shell
        .broker
        .decoding(resource.resource_id)
        .expect("the ledger reads")
        .expect("the interpretation is recorded");
    assert_eq!(
        offered
            .projection
            .decisions
            .iter()
            .map(|decision| decision.option_id.as_str())
            .collect::<Vec<_>>(),
        [
            "accept",
            "accept-for-session",
            "decline",
            "decline-and-stop"
        ]
    );

    let binding = shell.broker.binding_state(instance).expect("the instance");
    let responded = shell
        .runtime
        .block_on(shell.broker.agent_approval_respond(
            &kr_worker::broker::Caller {
                actor_id: ActorId::new("owner").expect("an actor"),
                grant_id: None,
                ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                device_id: None,
            },
            &AgentApprovalRespondParams {
                target: AgentMutationTarget {
                    subject: kr_worker::broker::subject(common::session::session(), instance),
                    binding_revision: binding.binding_revision,
                },
                resource_id: resource.resource_id,
                option_id: "accept-for-session".to_owned(),
            },
            kr_ipc::now_ms(),
        ))
        .expect("the answer reaches the server");
    drop(responded);
    // The server read one response, for the request it asked, in a shape the pinned release's
    // schema accepts (the stand-in checks every frame), and told the terminal it was answered.
    launched.prints("TUI: serverRequest/resolved");
    launched.prints("TUI: turn/completed");
    eventually("the resource is resolved", || {
        shell
            .broker
            .pending(resource.resource_id)
            .is_some_and(|held| held.state == PendingState::Resolved)
    });
    let answers = std::fs::read_to_string(&received)
        .expect("the server noted what it read")
        .lines()
        .filter(|line| line.starts_with("response "))
        .count();
    assert_eq!(answers, 1, "one response reached the server");
}

/// KR-REQ-11.32: a message at the connector's limit, which the host lowers from the package's
/// larger statement to its own 1 MiB, is carried both ways through the gateway: the terminal's
/// request to start a turn, and the server's notification of what the agent said.
#[test]
fn kr_req_11_32_a_message_at_the_limit_is_carried_both_ways_through_a_gateway() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "limit",
        &[("STAND_IN", "stay"), ("STAND_IN_PAD", "1048576")],
    );
    launched.prints("TUI: item/agentMessage/delta");
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
}

/// KR-REQ-11.32: a message above the limit ends the connection, and with it the server: the
/// terminal is told the connection is gone and the server is ended.
#[test]
fn kr_req_11_32_a_message_above_the_limit_ends_the_connection_and_the_server() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "over",
        &[("STAND_IN", "stay"), ("STAND_IN_PAD", "1048577")],
    );
    assert_eq!(launched.ends().code(), Some(1), "{}", launched.printed());
    assert!(
        launched.printed().contains("Error: remote app server"),
        "the terminal was told the connection was gone: {}",
        launched.printed()
    );
    let servers = shell.servers();
    eventually("the server ended with the connection", || {
        servers.iter().all(|server| {
            kr_ipc::identity::process_state(server) == kr_ipc::identity::ProcessState::Ended
        })
    });
}

/// KR-REQ-11.32: a terminal that stops reading, as one that is stopped does, loses its connection
/// when a message cannot reach it, and the server it was served by ends; the terminal itself is
/// left alone.
#[test]
fn kr_req_11_32_a_terminal_that_stops_reading_loses_its_connection_and_its_server_ends() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "stopped",
        &[("STAND_IN", "stop-reading"), ("STAND_IN_PAD", "1048576")],
    );
    launched.prints("TUI: a turn is running");
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    eventually("the server ended with the connection", || {
        kr_ipc::identity::process_state(&servers[0]) == kr_ipc::identity::ProcessState::Ended
    });
    assert!(
        launched.child.try_wait().expect("readable").is_none(),
        "the stopped terminal is left alone"
    );
}

/// KR-REQ-12.07: a backend whose runtime directory has a space in its name is served as any other:
/// the address the launcher writes is one element of the program's arguments, and the session runs.
#[test]
fn kr_req_12_07_a_runtime_directory_with_a_space_is_served_as_any_other() {
    let shell = Gateway::with(true, "with space");
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let socket = directory_of(&answer).join("gw.sock");
    assert!(
        socket.to_string_lossy().contains("with space"),
        "{socket:?}"
    );
    let mut launched = shell.launch(&answer, "spaced", &[("STAND_IN", "stay")]);
    launched.prints("TUI: turn/completed");
}

/// KR-REQ-11.33: the key a terminal signs in with is forwarded to the server, so that signing in
/// works, and is kept nowhere: not in the broker's resources, and not in a byte of what the
/// session wrote to disk, its ledger included.
#[test]
fn kr_req_11_33_a_credential_a_terminal_signs_in_with_is_kept_nowhere() {
    const KEY: &str = "sk-SECRET-LOGIN-KEY-5c1d9e";
    let shell = Gateway::with_ledger_on_disk();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "login",
        &[
            ("STAND_IN", "stay,login"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_API_KEY", KEY),
        ],
    );
    // The server answered the sign-in, so the request reached it, and the session went on.
    launched.prints("TUI: the sign-in was refused; the stand-in goes on");
    launched.prints("TUI: turn/completed");
    let instance = shell.announcement().instance.application_instance_id;
    let intents = shell.broker.client_requests().expect("the records read");
    let kept = |name: &str| {
        let intent = intents
            .iter()
            .find(|intent| intent.method.as_str().contains(name))
            .unwrap_or_else(|| panic!("the {name} request was recorded: {intents:?}"));
        shell.broker.source(instance, &intent.source).is_some()
    };
    assert!(
        kept("turn"),
        "the control: an ordinary request's bytes are retained as a source event"
    );
    assert!(
        !kept("login"),
        "the sign-in request, which carries the key, is retained nowhere"
    );
    let snapshot = format!(
        "{:?} {:?}",
        shell.broker.resource_snapshot(),
        shell.broker.pending_resources()
    );
    assert!(
        !snapshot.contains(KEY),
        "the broker's resources hold the key"
    );
    let _ = launched.child.kill();
    let _ = launched.ends();
    let mut searched = 0_usize;
    let mut directories = vec![shell.placed.host.root().to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() {
                let bytes = std::fs::read(&path).unwrap_or_default();
                searched += 1;
                assert!(
                    !bytes
                        .windows(KEY.len())
                        .any(|window| window == KEY.as_bytes()),
                    "{} holds the key",
                    path.display()
                );
            }
        }
    }
    assert!(searched > 0, "something was searched");
    assert!(
        shell
            .placed
            .host
            .root()
            .join("broker-ledger.sqlite")
            .is_file(),
        "and the ledger was among it"
    );
}

/// KR-REQ-11.35: a fault in the broker's ledger in the middle of live traffic does not stop the
/// terminal's session: the terminal's answer to an approval still reaches the server and the turn
/// completes, the gateway reads `native_only_volatile` with the gap open, and rich work is refused
/// as unavailable rather than carried out without a record.
#[test]
fn kr_req_11_35_a_ledger_fault_in_live_traffic_keeps_the_session_and_fences_rich_work() {
    use kr_protocol::gateway::GatewayMode;

    let shell = Gateway::with_ledger_on_disk();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("answer");
    let mut launched = shell.launch(
        &answer,
        "fault",
        &[
            ("STAND_IN", "stay,answer-when-released"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    assert_eq!(shell.broker.mode(), GatewayMode::Normal, "healthy before");
    assert!(shell.broker.gap().is_none());
    shell
        .broker
        .refuse_ledger_writes(true)
        .expect("the ledger stops taking writes");

    // The terminal answers, and the session goes on to its end.
    std::fs::write(&release, b"answer").expect("the terminal is released");
    launched.prints("TUI: turn/completed");
    assert_eq!(shell.broker.mode(), GatewayMode::NativeOnlyVolatile);
    let gap = shell.broker.gap().expect("the gap is open");
    assert!(gap.is_open(), "{gap:?}");
    assert!(
        gap.native_responses.get() >= 1,
        "the answer was arbitrated in memory: {gap:?}"
    );
    let fenced = shell
        .broker
        .require_rich_work()
        .expect_err("rich work is fenced");
    assert_eq!(
        fenced.code(),
        kr_protocol::error::ErrorCode::UpstreamUnavailable
    );
}

/// KR-REQ-07.60 and KR-REQ-12.07: a program that was started and never connects, as one that ran as
/// typed does not, ends the instance and the server at the bound, and the program is left to run.
/// The server is started and recorded before the launch commits, and the instance is a gateway's.
#[test]
fn kr_req_07_60_a_program_that_never_connects_ends_its_instance_and_server_at_the_bound() {
    let shell = Gateway::new();
    shell.backends.connect_within(Duration::from_secs(5));
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    // The server is read at the commit, before the bound begins to run.
    let (arrived, go) = shell.backends.pause_before_committing();
    let mut launched = shell.launch(&answer, "idle", &[("STAND_IN", "idle")]);
    shell.at_the_confirmation(arrived);
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "the server was started and recorded");
    go.send(()).expect("the launch waits");
    let started = shell.announcement();
    assert_eq!(
        started.instance.mode,
        kr_protocol::broker::IntegrationMode::Gateway
    );
    let ended = shell.announcement();
    assert!(ended.instance.ended_at.is_present(), "{ended:?}");
    eventually("the server ended at the bound", || {
        kr_ipc::identity::process_state(&servers[0]) == kr_ipc::identity::ProcessState::Ended
    });
    assert!(
        launched.child.try_wait().expect("readable").is_none(),
        "and the program that never connected is left running"
    );
}

/// KR-REQ-12.07: a launch lost to a retirement between the server being started and the commit
/// runs the program as typed, and the closure that retired the backend ends its server.
#[test]
fn kr_req_12_07_a_launch_lost_to_a_retirement_ends_its_server() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let (arrived, release) = shell.backends.pause_before_committing();
    let mut launched = shell.launch(&answer, "lost", &[]);
    shell.at_the_confirmation(arrived);
    let servers = shell.servers();
    assert_eq!(servers.len(), 1, "the server was started before the commit");
    let _ = shell.backends.close();
    // The retirement ends the admission wherever it is, the pause with it, so there may be nobody
    // left to let go; the launch is abandoned either way.
    let _ = release.send(());
    assert_eq!(launched.ends().code(), Some(2), "the program ran as typed");
    // The server belongs to the closure now, which ends it once the acceptance is delivered.
    let _entered = shell.runtime.enter();
    shell
        .runtime
        .block_on(shell.backends.end_servers(tokio::time::Instant::now()));
    eventually("the server ended", || {
        kr_ipc::identity::process_state(&servers[0]) == kr_ipc::identity::ProcessState::Ended
    });
}

/// KR-REQ-12.07: a close ends a backend's instance before it takes down what the backend
/// published, so whoever finds the registration gone finds nothing of the launch held.
#[test]
fn kr_req_12_07_a_close_ends_the_instance_before_it_takes_down_the_registration() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let mut launched = shell.launch(
        &answer,
        "closing",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    launched.prints("TUI: turn/completed");
    let instance = shell.announcement().instance.application_instance_id;
    assert!(shell.broker.binding_state(instance).is_ok(), "bound");
    assert!(registration.exists(), "published");
    let (arrived, go_on) = shell.backends.pause_before_removing_files();
    let backends = Arc::clone(&shell.backends);
    let closing = std::thread::spawn(move || backends.close());
    arrived
        .recv_timeout(LIVENESS)
        .expect("the close reaches the files");
    assert!(
        shell.broker.binding_state(instance).is_err(),
        "the instance and its bindings are gone before anything is taken down"
    );
    assert!(registration.exists(), "and the registration is still there");
    go_on.send(()).expect("the close goes on");
    let _ = closing.join().expect("the close finishes");
    assert!(!registration.exists(), "and then it is taken down");
}

/// KR-REQ-07.60 and KR-REQ-07.61: a session's closure ends the server of a backend after the
/// acceptance of the close is delivered, and what the server started with it. The requester of a
/// close may be a command the server started, so that command is still running when the acceptance
/// is delivered, though the terminal sends a request after the close is admitted and so loses its
/// connection: here the command waits for the test to say the acceptance is out, and shows it was
/// alive. Then the gate is released, and when the closure is over the server and the command have
/// ended, the server among the processes the closure names as terminated.
///
/// KR-REQ-07.61 is the macOS sentence of its paragraph, so only a run of this case on macOS shows
/// it; on Linux the same assertions show the route of KR-REQ-07.60. The closing assertions show that
/// the server and the processes the session recorded below it are gone. They do not show a worker
/// that dies, nor what happens to a process outside the server's tree.
#[test]
fn kr_req_07_60_a_close_ends_the_server_and_what_it_started_after_the_acceptance() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let delivered = shell.placed.host.root().join("delivered");
    let alive = shell.placed.host.root().join("alive");
    // A command that waits for the acceptance to be delivered and then says it was alive.
    let requester = serde_json::json!([
        "/bin/sh",
        "-c",
        "while [ ! -e \"$0\" ]; do sleep 0.25; done; : > \"$1\"; sleep 120",
        delivered,
        alive
    ])
    .to_string();
    let ask = shell.placed.host.root().join("ask");
    let speak = shell.placed.host.root().join("speak");
    let mut launched = shell.launch(
        &answer,
        "closure",
        &[
            ("STAND_IN", "stay,request-when-released,write-when-released"),
            ("STAND_IN_COMMAND", &requester),
            ("STAND_IN_RELEASE", ask.to_str().expect("a text path")),
            ("STAND_IN_SPEAK", speak.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: turn/completed");
    eventually("the session recorded what the server started", || {
        !shell.started_by_servers().is_empty()
    });
    let server = shell.servers().remove(0);
    let started = shell.started_by_servers();
    let _entered = shell.runtime.enter();
    let (acceptance, gate) = shell
        .view
        .runtime
        .close(kr_protocol::session::ClosureReason::CloseRequested);
    assert!(acceptance.initiated);
    // The terminal asks something of the server while the close waits for its acceptance to be
    // delivered. The instance is gone, so the host cannot carry the request and ends the
    // connection, and the terminal with it; the server is not the connection's to end.
    std::fs::write(&ask, b"ask").expect("the terminal is released");
    let status = launched.ends();
    assert_eq!(status.code(), Some(1), "{}", launched.printed());
    // The server writes now, with nobody to carry what it says. Its write has to go, or it would
    // end its commands; the file beside the one that released it says it did.
    std::fs::write(&speak, b"speak").expect("the server is released");
    let spoke = shell.placed.host.root().join("speak.spoke");
    eventually("the server wrote", || spoke.exists());
    assert_eq!(
        std::fs::read_to_string(&spoke).expect("what the server said"),
        "wrote",
        "the server's write failed, so it ended its commands"
    );
    // The acceptance is delivered, and the command that asked for the close is still there to read
    // it: nothing has been signalled.
    std::fs::write(&delivered, b"delivered").expect("the acceptance is delivered");
    eventually(
        "the command was alive when the acceptance was delivered",
        || alive.exists(),
    );
    gate.release();
    let closure = shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, shell.view.runtime.wait_closed()).await })
        .expect("the session closes");
    for process in std::iter::once(&server).chain(&started) {
        assert_eq!(
            kr_ipc::identity::process_state(process),
            kr_ipc::identity::ProcessState::Ended,
            "{process:?} ended with the session"
        );
    }
    assert!(
        closure
            .terminated
            .iter()
            .any(|terminated| terminated.identity == server && !terminated.forced),
        "the closure names the server, ended without force: {:?}",
        closure.terminated
    );
}

/// KR-REQ-07.60, KR-REQ-07.53 and KR-REQ-07.67: a server that ignores both the end of its input and
/// a terminate, with a command that ignores a terminate too, is ended by force with the command
/// when the program ends, and neither is forced before five seconds after the program's end began
/// the ending. Each is watched from the moment the program is killed, so a command forced early is
/// seen to be.
#[test]
fn kr_req_07_60_a_stubborn_server_and_its_command_end_by_force_with_the_program() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "stubborn",
        &[
            ("STAND_IN", "stay,ignore-eof,ignore-term"),
            ("STAND_IN_COMMAND", STUBBORN),
        ],
    );
    launched.prints("TUI: turn/completed");
    // The command is recorded below the server while it runs, and has started a process of its own,
    // which a shell does once it has set up what it ignores: the frames the session carried had it
    // look.
    eventually("the session recorded what the server started", || {
        shell.started_by_servers().len() >= 2
    });
    let server = shell.servers().remove(0);
    let started = shell.started_by_servers();
    let processes: Vec<ProcessStartIdentity> = std::iter::once(server).chain(started).collect();
    let killed = Instant::now();
    let watching = {
        let processes = processes.clone();
        std::thread::spawn(move || {
            let mut seen: Vec<Option<Duration>> = vec![None; processes.len()];
            while seen.iter().any(Option::is_none) && killed.elapsed() < LIVENESS {
                for (process, at) in processes.iter().zip(seen.iter_mut()) {
                    if at.is_none()
                        && kr_ipc::identity::process_state(process)
                            == kr_ipc::identity::ProcessState::Ended
                    {
                        *at = Some(killed.elapsed());
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            seen
        })
    };
    let _ = launched.child.kill();
    let _ = launched.ends();
    let seen = watching.join().expect("the watch is joined");
    for (process, went) in processes.iter().zip(seen) {
        let went = went.unwrap_or_else(|| panic!("{process:?} ended with the program"));
        assert!(
            went >= Duration::from_secs(5),
            "{process:?} was forced {went:?} after the program was killed"
        );
    }
}

/// KR-REQ-07.61: what the server starts for the program belongs to the program's instance: a
/// process below the server is placed under it, and a process outside the session is placed under
/// no instance.
#[test]
fn kr_req_07_61_a_process_the_server_started_is_placed_under_the_programs_instance() {
    use kr_worker::questions::binding::{AgentBindings as _, AgentPlacement};

    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "placed",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    launched.prints("TUI: turn/completed");
    let instance = shell.announcement().instance.application_instance_id;
    eventually("the session recorded what the server started", || {
        !shell.started_by_servers().is_empty()
    });
    for process in shell.started_by_servers() {
        match shell.broker.binding_of(&process) {
            AgentPlacement::Bound(binding) => {
                assert_eq!(binding.application_instance_id, instance);
            }
            other => panic!("{process:?} is below the server, and is placed {other:?}"),
        }
    }
    let outside = kr_ipc::identity::current_process_start_identity().expect("this process");
    assert_eq!(
        shell.broker.binding_of(&outside),
        AgentPlacement::Unbound,
        "a process outside the session is under no instance"
    );
}

/// KR-REQ-07.60: a server that dies first, leaving its command running, leaves nothing: the
/// command was recorded while the server ran, and the program's end finds it.
#[test]
fn kr_req_07_60_a_server_that_dies_first_leaves_no_command_behind() {
    let shell = Gateway::new();
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let release = shell.placed.host.root().join("release");
    let mut launched = shell.launch(
        &answer,
        "dies",
        &[
            ("STAND_IN", "die-first,answer-when-released"),
            ("STAND_IN_COMMAND", COMMAND),
            ("STAND_IN_RELEASE", release.to_str().expect("a text path")),
        ],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    eventually("the session recorded what the server started", || {
        !shell.started_by_servers().is_empty()
    });
    let started = shell.started_by_servers();
    std::fs::write(&release, b"go").expect("the terminal is released");
    // The server dies as the approval is answered, with its command running; the program loses its
    // connection and leaves with an error.
    assert_eq!(launched.ends().code(), Some(1), "{}", launched.printed());
    for process in &started {
        eventually("what the server started was ended", || {
            kr_ipc::identity::process_state(process) == kr_ipc::identity::ProcessState::Ended
        });
    }
}
