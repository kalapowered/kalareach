//! The forwarder against the worker's own listener.
//!
//! Every case here but the last runs the real composition: the worker's gateway binds the endpoint,
//! launches a stand-in application through the same launch path production uses, and writes the
//! registration and the owner-only credential file into that application's environment. The
//! application then starts `kr-hook claude-code hook` itself, as Claude Code starts a hook, so the
//! process the kernel names on the accepted socket is a process the launched application started.
//!
//! The last case stands in for the worker's listener, on the private endpoint the platform gives a
//! launch: a socket on Unix, a named pipe on Windows. The application it launches is a shell of its
//! own, `/bin/sh` or a copy of `cmd.exe`.

mod common;

use tokio::io::AsyncWriteExt as _;

use common::{
    ATTEMPTS, LIVENESS, Placed, Ran, Reached, hook_reaching, launched, read_line, run_with_input,
};

/// A `SessionStart` payload as Claude Code writes it on a hook's standard input.
const SESSION_START: &[u8] = br#"{"session_id":"4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11","transcript_path":"/tmp/t.jsonl","cwd":"/tmp","hook_event_name":"SessionStart","source":"startup"}"#;

/// KR-REQ-11.43, KR-REQ-12.14: a hook the launched application starts reaches the private socket
/// the registration names, presents the launch's private exchange and its own process, and is
/// admitted as the installed bridge's hook; the process the kernel named is that hook, not the
/// application. The hook still answers exactly `{}` and exits 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_14_a_hook_the_launched_application_starts_is_admitted() {
    let placed = Placed::new();
    let mut launch = launched::Launch::start(
        &placed,
        &placed.forwarder,
        launched::installed(
            &placed.forwarder,
            &[
                kr_worker::broker::BridgeSurface::Hook,
                kr_worker::broker::BridgeSurface::Channel,
            ],
        ),
    );
    assert!(
        launch
            .gateway
            .registration()
            .expect("the launch publishes a registration")
            .contains(if cfg!(windows) {
                r"endpoint=\\.\pipe\"
            } else {
                "endpoint=/"
            }),
        "the registration names the private endpoint the platform gives a launch"
    );
    assert_eq!(
        launch
            .broker
            .binding_state(launched::instance())
            .expect("the launch registered its instance")
            .mode,
        kr_protocol::broker::IntegrationMode::NativeBridge,
        "the application is integrated through a bridge beside its unchanged terminal"
    );
    let request = launch.hook(SESSION_START);
    let admitted = launch.accept().await.expect("the hook is admitted");
    assert_eq!(admitted.surface, kr_worker::broker::BridgeSurface::Hook);
    assert_ne!(
        admitted.process.identity.pid.get(),
        u64::from(launch.application.id()),
        "the admitted process is the hook the application started, not the application"
    );
    assert_eq!(
        admitted
            .process
            .starter
            .as_ref()
            .map(|starter| starter.pid.get()),
        Some(u64::from(launch.application.id())),
        "and the application started it itself"
    );
    assert!(
        admitted.process.started.is_some(),
        "the kernel's forward-only record of its start is read"
    );
    // The worker reads the observation the hook sent behind its hello and closes the connection,
    // which is what the hook waits for before it answers.
    let report = tokio::time::timeout(LIVENESS, launch.gateway.observe_hook(admitted))
        .await
        .expect("the observation arrives in time")
        .expect("its observation is applied");
    assert_eq!(
        report.observation.event,
        kr_worker::broker::ObservedEvent::ThreadStarted
    );
    let outcome = launched::outcome(&request);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, b"{}\n");
    assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);
}

/// KR-REQ-11.43: the launch binding and the private exchange are both required. A hook that
/// presents a credential other than the launch's is refused, and so is the forwarder with the right
/// files when the launched application did not start it. Each still answers `{}` and exits 0, so a
/// refusal changes nothing about what the application does.
///
/// KR-REQ-12.14, the part about the per-launch credential: a hook that presents a credential other
/// than the launch's is refused as a failure of the private exchange. Not shown here: the private
/// endpoint, or a browser origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_11_43_the_wrong_exchange_or_a_process_the_application_did_not_start_is_refused() {
    let placed = Placed::new();
    let mut launch = launched::Launch::start(
        &placed,
        &placed.forwarder,
        launched::installed(&placed.forwarder, &[kr_worker::broker::BridgeSurface::Hook]),
    );

    // The forwarder, run by this test rather than by the application, with the launch's own
    // registration and credential in its environment.
    let registration = launch.runtime.join("registration");
    let deadline = std::time::Instant::now() + LIVENESS;
    while !registration.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the registration is written"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut outsider = placed.command(&["claude-code", "hook"]);
    outsider
        .env("KR_REGISTRATION", &registration)
        .env("KR_SESSION", "the-session-this-process-names");
    let running = std::thread::spawn(move || run_with_input(outsider, SESSION_START));
    let refused = launch
        .accept()
        .await
        .expect_err("a process the application did not start is refused");
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused}"
    );
    assert!(
        refused.to_string().contains("was not started by"),
        "{refused}"
    );
    let ran = running.join().expect("the outsider ran");
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, b"{}\n");

    // The application's own hook, with a credential other than the launch's.
    std::fs::write(launch.credential_file(), "0".repeat(64)).expect("the credential is replaced");
    let request = launch.hook(SESSION_START);
    let refused = launch
        .accept()
        .await
        .expect_err("the wrong private exchange is refused");
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        refused.to_string().contains("private exchange"),
        "{refused}"
    );
    let outcome = launched::outcome(&request);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, b"{}\n");
    assert!(
        outcome.stderr.contains("without admitting"),
        "the hook says why on standard error only: {}",
        outcome.stderr
    );
}

/// KR-REQ-11.43, KR-REQ-12.14: a connection that presents only an environment session
/// identifier, or presents another process's identity with the right exchange, is refused: the
/// kernel's naming of the peer and the private exchange decide, never what the environment says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_11_43_a_session_identifier_alone_or_a_borrowed_identity_is_refused() {
    use tokio::io::AsyncWriteExt as _;
    let placed = Placed::new();
    let launch = launched::Launch::start(
        &placed,
        &placed.forwarder,
        launched::installed(&placed.forwarder, &[kr_worker::broker::BridgeSurface::Hook]),
    );
    let endpoint = launch.gateway.address().for_diagnostics();
    let application = kr_ipc::identity::process_start_identity(launch.application.id())
        .expect("the application's identity");
    let this = kr_ipc::identity::current_process_start_identity().expect("this process");
    let credential = std::fs::read_to_string(launch.credential_file()).expect("the credential");
    let bridge = serde_json::json!({"application": "claude-code", "surface": "hook"});
    let cases = [
        (
            "a session identifier and nothing else",
            serde_json::json!({"kr_hello": {
                "credential": "",
                "pid": this.pid.get(),
                "start": this.start_value.get(),
                "session": "the-session-this-process-names",
                "bridge": bridge,
            }}),
        ),
        (
            "the launched application's identity, borrowed",
            serde_json::json!({"kr_hello": {
                "credential": credential.trim(),
                "pid": application.pid.get(),
                "start": application.start_value.get(),
                "session": null,
                "bridge": bridge,
            }}),
        ),
    ];
    for (case, hello) in cases {
        let address = endpoint.clone();
        let connecting = tokio::spawn(async move {
            let mut stream = common::connect(&address).await;
            let mut line = hello.to_string().into_bytes();
            line.push(b'\n');
            stream.write_all(&line).await.expect("the hello is written");
            stream
        });
        let refused = launch.accept().await.expect_err(case);
        assert_eq!(
            refused.code(),
            kr_protocol::error::ErrorCode::PermissionDenied,
            "{case}: {refused}"
        );
        drop(connecting.await.expect("the connection was made"));
    }
}

/// Presents `hello` on the private socket the launch published, and returns what the accept path
/// refuses it with.
#[cfg(unix)]
async fn refused_with(
    launch: &launched::Launch,
    hello: serde_json::Value,
) -> kr_worker::broker::BrokerError {
    let address = launch.gateway.address().for_diagnostics();
    let connecting = tokio::spawn(async move {
        let mut stream = common::connect(&address).await;
        let mut line = hello.to_string().into_bytes();
        line.push(b'\n');
        stream.write_all(&line).await.expect("the hello is written");
        stream
    });
    let refused = launch
        .accept()
        .await
        .expect_err("the connection is refused");
    drop(connecting.await.expect("the connection was made"));
    refused
}

/// KR-REQ-12.14: a connection that carries a header a browser adds is refused for that header, on
/// the private socket a launch publishes.
///
/// Each header in the listener's list, and one of them in capitals, is written in the hello of a
/// connection that presents the launch's own private exchange and this process as the kernel names
/// it, so the header is all that is wrong with it up to the check of who started the process. The
/// refusal names the header, and does not name that later check. The control is the same hello with
/// no header, which gets as far as that check and is refused by it: so the refusal above was the
/// header's, and the check for a browser comes first.
///
/// The entry is `Launch::accept`, which calls `NativeGateway::accept_bridge`: the program's own
/// `accept_next`, `open`, `authenticate_bridge` and `admit`, in the order its backend takes them.
/// It leaves out what the backend adds around them: the wait for the launch to commit, the check
/// that the registered process executes what was hashed, and the bound on admissions in flight. Not
/// shown here: Windows, where the worker's endpoint suite sends the header over the named pipe.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_14_a_connection_carrying_a_browsers_header_is_refused_for_that_header() {
    let placed = Placed::new();
    let launch = launched::Launch::start(
        &placed,
        &placed.forwarder,
        launched::installed(&placed.forwarder, &[kr_worker::broker::BridgeSurface::Hook]),
    );
    let this = kr_ipc::identity::current_process_start_identity().expect("this process");
    let credential = std::fs::read_to_string(launch.credential_file()).expect("the credential");
    let hello = |headers: serde_json::Value| {
        serde_json::json!({"kr_hello": {
            "credential": credential.trim(),
            "pid": this.pid.get(),
            "start": this.start_value.get(),
            "session": null,
            "headers": headers,
            "bridge": {"application": "claude-code", "surface": "hook"},
        }})
    };
    let not_started_by = "was not started by";

    let control = refused_with(&launch, hello(serde_json::json!({}))).await;
    assert_eq!(
        control.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        control.to_string().contains(not_started_by),
        "without a header the connection is refused for the process that is not the application's \
         own: {control}"
    );

    let mut names: Vec<String> = kr_worker::broker::listener::BROWSER_HEADERS
        .iter()
        .map(|header| (*header).to_owned())
        .collect();
    names.push("Origin".to_owned());
    for name in names {
        let refused = refused_with(
            &launch,
            hello(serde_json::json!({ name.as_str(): "https://example.test" })),
        )
        .await;
        assert_eq!(
            refused.code(),
            kr_protocol::error::ErrorCode::PermissionDenied,
            "{name}: {refused}"
        );
        assert!(
            refused.to_string().contains(&name),
            "{name} is the reason the connection is refused: {refused}"
        );
        assert!(
            !refused.to_string().contains(not_started_by),
            "{name}: the check for a browser comes before the check of who started the process: \
             {refused}"
        );
    }
}

/// KR-REQ-05.09: the host validates the integration's installation before it accepts anything
/// from it. The forwarder at a path the installation did not put in place is refused, and so is a
/// hook when the installed recipe registered no hooks, although the launch binding and the
/// private exchange are both right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_05_09_a_bridge_the_installation_did_not_put_in_place_is_refused() {
    let placed = Placed::new();
    let elsewhere = placed
        .host
        .root()
        .join("bin")
        .join(format!("kr-hook-elsewhere{}", std::env::consts::EXE_SUFFIX));
    kr_ipc::testing::place_program(&placed.forwarder, &elsewhere);
    let mut launch = launched::Launch::start(
        &placed,
        &elsewhere,
        launched::installed(&placed.forwarder, &[kr_worker::broker::BridgeSurface::Hook]),
    );
    let request = launch.hook(SESSION_START);
    let refused = launch
        .accept()
        .await
        .expect_err("a forwarder the installation did not put in place is refused");
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        refused.to_string().contains("installed forwarder"),
        "{refused}"
    );
    let outcome = launched::outcome(&request);
    assert_eq!((outcome.code, outcome.stdout.as_slice()), (0, &b"{}\n"[..]));
    drop(launch);
    // One placed program is held at a time, so this one is let go of before the next is placed.
    drop(placed);

    let placed = Placed::new();
    let mut launch = launched::Launch::start(
        &placed,
        &placed.forwarder,
        launched::installed(
            &placed.forwarder,
            &[kr_worker::broker::BridgeSurface::Channel],
        ),
    );
    let request = launch.hook(SESSION_START);
    let refused = launch
        .accept()
        .await
        .expect_err("a registration the installation does not have is refused");
    assert!(
        refused.to_string().contains("hook registration"),
        "{refused}"
    );
    let outcome = launched::outcome(&request);
    assert_eq!((outcome.code, outcome.stdout.as_slice()), (0, &b"{}\n"[..]));
}

/// KR-REQ-12.14, KR-REQ-11.43: the private exchange is what decides. This listener stands in for
/// the worker's on this platform's own private endpoint (a socket on Unix, a named pipe on
/// Windows): the forwarder reaches it there only, presents exactly the credential the owner-only
/// file holds and its own process as the operating system reads it, declares which bridge it is,
/// and waits for the admission before it answers `{}`. A listener that closes without admitting it,
/// or never answers at all, changes nothing about its answer, and the one that never answers
/// cannot hold it past its deadline: the forwarder ends at that deadline with the listener still
/// silent, and the deadline is inside the one-second timeout the package registers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_14_over_the_private_endpoint_the_forwarder_presents_the_launch_credential() {
    let placed = Placed::new();
    let credential = "5e".repeat(32);
    let files = placed.host.root().join("files");
    kr_ipc::paths::create_private_directory(&files).expect("a private directory");
    let credential_file = files.join("credential");
    kr_ipc::paths::create_new_owner_only_file(&credential_file, credential.as_bytes())
        .expect("the credential is written");

    for answer in ["admit", "close", "withhold"] {
        // A forwarder the machine kept from the listener for its whole deadline answered without
        // reaching it, and one that reached it so late that its deadline passed before the
        // exchange was through ended without the listener's answer. Neither shows anything about
        // what the listener does: another is started, against a listener of its own, and the
        // forwarder's own account of why it ended decides that it is let go.
        let mut interrupted = Vec::new();
        let ran = 'exchanged: {
            for _ in 0..ATTEMPTS {
                let reached = hook_reaching(
                    &files,
                    answer,
                    answer,
                    |stand_in| {
                        let registration = files.join(format!("registration.{answer}"));
                        std::fs::write(
                            &registration,
                            format!(
                                "endpoint={}\nprofile=lp-1\n\
                                 instance=02020202-0202-0202-0202-020202020202\npid=1\nstart=1\n\
                                 credential={}\nframing=json_lines\n",
                                stand_in.address,
                                credential_file.display()
                            ),
                        )
                        .expect("the registration is written");
                        let mut command = placed.command(&["claude-code", "hook"]);
                        command.env("KR_REGISTRATION", &registration);
                        tokio::task::spawn_blocking(move || run_with_input(command, SESSION_START))
                    },
                    |_| {},
                )
                .await;
                match exchange(answer, &credential, reached).await {
                    Ok(ran) => break 'exchanged ran,
                    Err(Interrupted(ran)) => {
                        assert_eq!(ran.code, Some(0), "{answer}: {}", ran.stderr);
                        assert_eq!(ran.stdout, b"{}\n", "{answer}");
                        assert!(
                            kr_hook::hook::ran_out_of_its_deadline(&ran.stderr),
                            "{answer}: the exchange with the forwarder broke, and the forwarder \
                             did not end by its deadline: {:?}",
                            ran.stderr
                        );
                        interrupted.push(ran.stderr);
                    }
                }
            }
            panic!(
                "{answer}: none of {ATTEMPTS} forwarders was through its exchange before its own \
                 deadline; the last said {:?}",
                interrupted.last()
            );
        };
        assert_eq!(ran.code, Some(0), "{answer}: {}", ran.stderr);
        assert_eq!(ran.stdout, b"{}\n", "{answer}");
        assert_eq!(
            ran.stderr.is_empty(),
            answer == "admit",
            "{answer}: anything but an admission is said on standard error only: {}",
            ran.stderr
        );
    }
}

/// A forwarder that ended, at its own deadline, before the exchange with it was through.
struct Interrupted(Ran);

/// Has the listener the forwarder reached answer it as `answer` says, and checks what the
/// forwarder presented, and returns the forwarder's run.
///
/// Whatever the forwarder does not wait for, it does not wait for: if it has gone by the time a
/// step needs it, the exchange is interrupted and the forwarder's run is handed back for the case
/// to judge.
async fn exchange(answer: &str, credential: &str, reached: Reached) -> Result<Ran, Interrupted> {
    let Reached {
        stand_in: _stand_in,
        mut stream,
        peer,
        running,
    } = reached;
    // The forwarder is not there for the next step: its run is all there is to hand back.
    macro_rules! gone {
        () => {
            return Err(Interrupted(running.await.expect("the forwarder ran")))
        };
    }

    let hello = read_line(&mut stream).await;
    if hello.is_empty() {
        gone!();
    }
    let hello: serde_json::Value = serde_json::from_slice(&hello).expect("the hello is JSON");
    let presented = &hello["kr_hello"];
    assert_eq!(presented["credential"], credential);
    assert_eq!(
        presented["bridge"],
        serde_json::json!({"application": "claude-code", "surface": "hook"})
    );
    // The process is the forwarder's own, as the operating system reads it now, while the
    // forwarder is waiting for this listener's answer.
    let pid = u32::try_from(presented["pid"].as_u64().expect("a process")).expect("a pid");
    let read = match kr_ipc::identity::query_process(pid) {
        kr_ipc::identity::ProcessQuery::Present(read) => read,
        // The forwarder ended, at its deadline, before this step: nothing is established about
        // the listener by it.
        kr_ipc::identity::ProcessQuery::Gone => gone!(),
        kr_ipc::identity::ProcessQuery::CannotEstablish(error) => {
            panic!("{answer}: the operating system would not say who the process is: {error}")
        }
    };
    assert_eq!(presented["start"].as_u64(), Some(read.start_value.get()));
    // The process the operating system names on the connection is the one the hello presents.
    assert_eq!(
        peer.pid,
        Some(pid),
        "{answer}: the kernel names the process that presented itself"
    );
    // And the host's own comparison takes it as the launch's private exchange.
    let launch_credential = kr_worker::broker::Credential::from_registration_text(credential)
        .expect("the launch credential");
    let bytes: Vec<u8> = (0..32)
        .map(|index| u8::from_str_radix(&credential[index * 2..index * 2 + 2], 16).expect("hex"))
        .collect();
    assert!(launch_credential.authenticates(&bytes));

    let ran = match answer {
        "admit" => {
            if stream
                .write_all(b"{\"kr_bridge\":{\"admitted\":\"hook\"}}\n")
                .await
                .is_err()
            {
                gone!();
            }
            // The observation comes behind the hello, and the forwarder waits for this end to
            // close once it has been read.
            let observation = read_line(&mut stream).await;
            if observation.is_empty() {
                gone!();
            }
            let observation: serde_json::Value =
                serde_json::from_slice(&observation).expect("the observation is JSON");
            assert_eq!(
                observation,
                serde_json::json!({"kr_observation": {
                    "event": "thread_started",
                    "thread": "4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11",
                    "detail": "startup",
                }})
            );
            drop(stream);
            running.await.expect("the forwarder ran")
        }
        "close" => {
            drop(stream);
            running.await.expect("the forwarder ran")
        }
        _ => {
            // The connection stays open and says nothing until the forwarder has ended, so the
            // forwarder ended with this listener still silent: the deadline it keeps from its own
            // start, and not the listener, ended it. It says how long it had run when it did, on
            // its own clock, and that is held against the one-second timeout the package
            // registers; how long the machine took to start the process and to let it end is not
            // the forwarder's, so it is not measured.
            let ran = running.await.expect("the forwarder ran");
            drop(stream);
            assert!(
                ran.took >= kr_hook::hook::HOOK_DEADLINE,
                "it waited for the listener until its deadline: {:?}",
                ran.took
            );
            common::assert_answered_inside(&ran, std::time::Duration::from_secs(1), answer);
            return Ok(ran);
        }
    };
    // A forwarder that answered at its deadline in either of these ended for want of time, not
    // because of what this listener did.
    if kr_hook::hook::ran_out_of_its_deadline(&ran.stderr) {
        return Err(Interrupted(ran));
    }
    Ok(ran)
}

/// Writes the first frame the forwarder presents, as the release's cut keeps it
/// (`bridge-hello.json` in `KR_RECORD_DIR`).
///
/// The registration and the listener are the case's own: the credential is one the worker
/// generates and publishes the way a launch does, and the endpoint is bound as the worker binds
/// one. The forwarder is the hook of this tree, started with the registration's path alone. Run it
/// in the release's own tree:
/// `KR_RECORD_DIR=<directory> cargo test -p kr-hook --test listener -- --ignored record_the_hello`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "records a release's hello for its cut; run by hand with KR_RECORD_DIR"]
async fn record_the_hello_the_forwarder_presents() {
    let directory = std::path::PathBuf::from(
        std::env::var_os("KR_RECORD_DIR").expect("KR_RECORD_DIR names where the record goes"),
    );
    let placed = Placed::new();
    let files = placed.host.root().join("files");
    kr_ipc::paths::create_private_directory(&files).expect("a private directory");
    let credential_file = files.join("credential");
    kr_worker::broker::Credential::generate()
        .expect("a credential")
        .write_file(&credential_file)
        .expect("the credential is published");
    let mut reached = hook_reaching(
        &files,
        "record",
        "record",
        |stand_in| {
            let registration = files.join("registration");
            std::fs::write(
                &registration,
                format!(
                    "endpoint={}\nprofile=lp-1\n\
                     instance=02020202-0202-0202-0202-020202020202\npid=1\nstart=1\n\
                     credential={}\nframing=json_lines\n",
                    stand_in.address,
                    credential_file.display()
                ),
            )
            .expect("the registration is written");
            let mut command = placed.command(&["claude-code", "hook"]);
            command.env("KR_REGISTRATION", &registration);
            tokio::task::spawn_blocking(move || run_with_input(command, SESSION_START))
        },
        |_| {},
    )
    .await;
    let mut hello = read_line(&mut reached.stream).await;
    assert!(!hello.is_empty(), "the forwarder presented itself");
    hello.push(b'\n');
    std::fs::write(directory.join("bridge-hello.json"), hello).expect("the record is written");
    drop(reached.stream);
    reached.running.await.expect("the forwarder ran");
}
