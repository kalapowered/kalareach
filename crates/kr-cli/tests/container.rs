//! `kr bridge --stdio` running inside a real container.
//!
//! The helper on the far side of a container bridge is the same command as the helper on the far
//! side of a WSL one, and the promise it has to keep is the same: a handshake that says the
//! request arrived from the network is refused, inside the container, before anything is
//! connected. That is what this suite drives, over the container's own standard streams.
//!
//! Where the machine has no container runtime, or the sandbox the suite runs in refuses the runtime
//! its user namespace, a case stands down with a line that names it and says why; a run that sets
//! `KR_REQUIRE_CONTAINER_RUNTIME` fails those cases instead.

#![cfg(unix)]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kr_protocol::actor::ActorIngress;
use kr_protocol::error::ErrorCode;
use kr_protocol::frame::{FrameCodec, StreamKind};
use kr_protocol::identity::{BridgeFrame, BridgeHello, BridgeTarget};
use kr_protocol::ids::{BuildId, EnvironmentId};
use kr_protocol::scalars::Uuid;

/// The runtime this suite uses, and the image it starts.
const RUNTIME: &str = "podman";
const IMAGE: &str = "docker.io/library/debian:stable-slim";

/// Where the command is mounted inside the container.
const MOUNTED_HELPER: &str = "/kr/kr";

/// How long the runtime is given to answer `--version`, and then to be collected when it has not.
const VERSION_BOUND: Duration = Duration::from_secs(60);

/// Returns false and stands the case down, saying why, when this machine cannot run containers for
/// it, and fails the case instead where the run requires a runtime.
fn runtime_available() -> bool {
    available_through(RUNTIME)
}

/// [`runtime_available`], for the program `runtime`. Only a program that is not there, or one that
/// the sandbox refuses its user namespace, is a reason to stand down: one that is there and fails
/// its `--version` is a broken install, and one that does not answer it is a stall. Both fail the
/// case, where a skip would pass every case that needs the runtime.
fn available_through(runtime: &str) -> bool {
    available_within(
        runtime,
        VERSION_BOUND,
        kr_ipc::testing::container_runtime::own_uid_map().as_deref(),
    )
}

/// [`available_through`], giving the runtime `bound` to answer `--version`, in a process whose
/// user-id map is `uid_map`: the namespace step is made only where that is not the initial user
/// namespace's.
fn available_within(runtime: &str, bound: Duration, uid_map: Option<&str>) -> bool {
    match asked_its_version(runtime, bound) {
        Version::NotThere => {
            kr_ipc::testing::container_runtime::unavailable(&format!(
                "{runtime} is not installed on this machine"
            ));
            false
        }
        Version::Ended(status) => {
            assert!(
                status.success(),
                "{runtime} is installed and `--version` ended with {status}"
            );
            match kr_ipc::testing::container_runtime::namespace_refusal_in(
                std::ffi::OsStr::new(runtime),
                uid_map,
            ) {
                None => true,
                Some(why) => {
                    kr_ipc::testing::container_runtime::unavailable(&why);
                    false
                }
            }
        }
        Version::Stalled { collected } => panic!(
            "{runtime} `--version` did not end within {bound:?}{}",
            if collected {
                ""
            } else {
                " and could not be ended"
            }
        ),
    }
}

/// What asking a runtime for its version came to.
#[derive(Debug)]
enum Version {
    /// There is no such program.
    NotThere,
    /// It answered, in the bound it was given.
    Ended(std::process::ExitStatus),
    /// It did not answer in that bound, and was ended; whether it was collected within
    /// [`VERSION_BOUND`], where a program the kernel does not let go is reported and not waited for.
    Stalled { collected: bool },
}

/// Asks `runtime` for its `--version`, giving it `bound` to answer. Any failure to start it other
/// than its absence fails the case.
fn asked_its_version(runtime: &str, bound: Duration) -> Version {
    let mut asked = match Command::new(runtime)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(asked) => asked,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Version::NotThere,
        Err(error) => panic!("{runtime} is installed and could not be started: {error}"),
    };
    let begun = Instant::now();
    loop {
        match asked.try_wait().expect("the state of the runtime's answer") {
            Some(status) => return Version::Ended(status),
            None if begun.elapsed() < bound => {
                std::thread::sleep(Duration::from_millis(20));
            }
            None => {
                let _ = asked.kill();
                let collected_by = Instant::now() + VERSION_BOUND;
                while matches!(asked.try_wait(), Ok(None)) && Instant::now() < collected_by {
                    std::thread::sleep(Duration::from_millis(20));
                }
                return Version::Stalled {
                    collected: matches!(asked.try_wait(), Ok(Some(_))),
                };
            }
        }
    }
}

/// The command, copied to a directory of this run's own so it can be mounted read-only.
fn mountable_command() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::TempDir::new().expect("a directory for the mounted command");
    let destination = directory.path().join("kr");
    kr_ipc::testing::place_program(std::path::Path::new(env!("CARGO_BIN_EXE_kr")), &destination);
    (directory, destination)
}

#[test]
fn the_helper_inside_a_container_refuses_a_handshake_that_declares_a_network_actor() {
    if !runtime_available() {
        return;
    }
    let (directory, _binary) = mountable_command();
    let mount = format!("{}:/kr:ro", directory.path().display());
    let mut child = match Command::new(RUNTIME)
        .args([
            "run",
            "--rm",
            "--interactive",
            "--user",
            "root",
            "--volume",
            &mount,
            "--",
            IMAGE,
            MOUNTED_HELPER,
            "bridge",
            "--stdio",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        // The runtime answered `--version` a moment ago, so one that cannot start the call is
        // broken, and a skip would pass the case without running it.
        Err(error) => panic!("{RUNTIME} could not start a container: {error}"),
    };
    let codec = FrameCodec::new(StreamKind::Control);
    let hello = BridgeFrame::Hello(Box::new(BridgeHello {
        protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
        build_id: BuildId::new("kr/test").expect("a build"),
        origin_environment_id: EnvironmentId::new(Uuid::from_bytes([8; 16])),
        // The one thing a bridge may never carry.
        origin_ingress: ActorIngress::PairedDevice,
        already_bridged: false,
        start: false,
        target: BridgeTarget::Controller,
    }));
    {
        let input = child.stdin.as_mut().expect("its standard input");
        input
            .write_all(&codec.encode_message(&hello).expect("the frame encodes"))
            .expect("writes to the helper");
        input.flush().expect("flushes");
    }
    let mut output = child.stdout.take().expect("its standard output");
    let mut prefix = [0_u8; 4];
    read_exact(&mut output, &mut prefix).expect("a length prefix");
    let declared = u32::from_be_bytes(prefix) as usize;
    assert!(declared <= StreamKind::Control.max_payload_len());
    let mut payload = vec![0_u8; declared];
    read_exact(&mut output, &mut payload).expect("a payload");
    let frame: BridgeFrame =
        kr_cbor::from_canonical_slice(&payload, &StreamKind::Control.cbor_limits())
            .expect("a bridge frame");
    match frame {
        BridgeFrame::Refused(error) => {
            assert_eq!(error.code, ErrorCode::PermissionDenied);
            assert!(
                error.message.contains("locally authenticated"),
                "{}",
                error.message
            );
        }
        other => panic!("expected a refusal from inside the container, got {other:?}"),
    }
    drop(child.stdin.take());
    let status = child.wait().expect("the container ends");
    assert_ne!(
        status.code(),
        Some(0),
        "a refused bridge does not exit zero"
    );
}

/// Only a runtime that is not there, or one that the sandbox refuses its user namespace, is a reason
/// to stand a case down. One that is there and fails its `--version` or its namespace step in any
/// other way is a broken install, and fails the case that asks.
#[test]
fn only_a_runtime_that_is_not_there_is_a_reason_to_skip() {
    assert!(matches!(
        asked_its_version("/nonexistent-runtime/podman", VERSION_BOUND),
        Version::NotThere
    ));

    let directory = tempfile::tempdir().expect("a directory");
    let runtime_that = |name: &str, body: &str| {
        let text = directory.path().join(format!("{name}.text"));
        std::fs::write(&text, format!("#!/bin/sh\n{body}\n")).expect("the stand-in runtime");
        let program = directory.path().join(name);
        kr_ipc::testing::place_program(&text, &program);
        program.display().to_string()
    };
    // The namespace step is made inside another user namespace (a sandbox that maps one id), and
    // not in the initial one.
    let sandbox = Some("      1000          0          1\n");
    let initial = Some("         0          0 4294967295\n");
    let working = runtime_that("working", "exit 0");
    assert!(available_within(&working, VERSION_BOUND, sandbox));

    let broken = runtime_that("broken", "exit 3");
    let failed = std::panic::catch_unwind(|| available_through(&broken));
    let said = failed.expect_err("a runtime that fails its version fails the case");
    let said = said.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        said.contains("is installed and `--version` ended with"),
        "{said}"
    );

    // One that does not answer is a stall, ended at the bound it was given, and fails the case.
    let stalled = runtime_that("stalled", "exec sleep 120");
    let failed =
        std::panic::catch_unwind(|| available_within(&stalled, Duration::from_secs(2), sandbox));
    let said = failed.expect_err("a runtime that does not answer fails the case");
    let said = said.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        said.contains("`--version` did not end within 2s"),
        "the call is named with the bound it was given: {said}"
    );
    // One whose namespace step fails in any way but the sandbox's refusal fails the case, with what
    // it said.
    let unshares_badly = runtime_that(
        "unshares_badly",
        "case \"$1\" in unshare) echo 'Error: the stand-in cannot' >&2; exit 125 ;; esac",
    );
    let failed =
        std::panic::catch_unwind(|| available_within(&unshares_badly, VERSION_BOUND, sandbox));
    let said = failed.expect_err("a namespace step that fails otherwise fails the case");
    let said = said.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(said.contains("the stand-in cannot"), "{said}");
    // The initial user namespace is not asked: the cases run there and fail for themselves.
    assert!(available_within(&unshares_badly, VERSION_BOUND, initial));
    // And it does not outlast the case: a runtime left running is left on a machine others share.
    // The case reads whether the helper collected the child it ended, and no process number, which
    // the kernel may give to another process once the child is collected.
    let asked = asked_its_version(&stalled, Duration::from_secs(2));
    assert!(
        matches!(asked, Version::Stalled { collected: true }),
        "the runtime that did not answer was not ended and collected: {asked:?}"
    );
}

/// What a child of the case below runs: a case on a machine with no container runtime, which
/// stands down where the run does not require one and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_machine_with_no_runtime() {
    assert!(!available_through("/nonexistent-runtime/podman"));
}

/// A case that finds no runtime says so in one line with its whole name, which a plain run shows,
/// and a run that requires a runtime fails the case instead, naming the variable.
#[test]
fn a_run_that_requires_a_runtime_fails_where_a_case_would_stand_down() {
    use kr_ipc::testing::account_launchd::run_fixture_as;
    use kr_ipc::testing::container_runtime::REQUIRE_VARIABLE;

    let program = std::env::current_exe().expect("this test program's path");
    let fixture = concat!(module_path!(), "::the_fixture_of_a_machine_with_no_runtime");
    let optional = run_fixture_as(&program, fixture, &[(REQUIRE_VARIABLE, None)]);
    assert!(optional.passed, "{}", optional.log);
    assert_eq!(
        optional
            .log
            .matches("stood down the_fixture_of_a_machine_with_no_runtime: ")
            .count(),
        1,
        "{}",
        optional.log
    );
    let required = run_fixture_as(
        &program,
        fixture,
        &[(REQUIRE_VARIABLE, Some(std::ffi::OsStr::new("1")))],
    );
    assert!(!required.passed, "{}", required.log);
    assert!(required.log.contains(REQUIRE_VARIABLE), "{}", required.log);
    assert!(!required.log.contains("stood down "), "{}", required.log);
}

fn read_exact(source: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = source.read(&mut buffer[filled..])?;
        if read == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        filled += read;
    }
    Ok(())
}
