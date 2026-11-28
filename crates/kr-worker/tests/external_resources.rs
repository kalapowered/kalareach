//! A program the worker starts outside the session's job: the closure lists it while it runs, and
//! nothing the session owns, records for a daemon to stop, or counts as accounted for names it.

use kr_protocol::identity::ProcessStartIdentity;
use kr_worker::ownership::{
    EXTERNAL, EXTERNAL_START_LIMIT, MAX_EXTERNAL_RESOURCES, OwnedProcesses, OwnershipBoundary,
};

fn this_process() -> ProcessStartIdentity {
    kr_ipc::identity::current_process_start_identity().expect("this process's identity")
}

fn owned() -> OwnedProcesses {
    OwnedProcesses::establish(
        OwnershipBoundary::TerminalGroup {
            group: std::process::id(),
            terminal: None,
        },
        this_process(),
    )
}

/// A program of this test's own that runs until the test ends it.
fn a_program_that_runs() -> std::process::Child {
    #[cfg(unix)]
    let mut command = {
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new("ping");
        command.args(["-n", "60", "127.0.0.1"]);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("a program that runs")
}

fn listed(owned: &OwnedProcesses) -> Vec<String> {
    owned
        .surviving_resources()
        .into_iter()
        .filter(|resource| resource.kind == EXTERNAL)
        .map(|resource| resource.detail)
        .collect()
}

/// KR-REQ-07.63: an external resource is listed by the closure while it runs, by base name and
/// identity, and it is never one of the processes the session owns or a daemon is to stop.
#[test]
fn an_external_program_is_listed_apart_from_the_owned_processes_while_it_runs() {
    let mut owned = owned();
    let mut program = a_program_that_runs();
    let identity = kr_ipc::identity::process_start_identity(program.id()).expect("its identity");
    owned.begin_external().expect("room for one");
    owned.add_external(identity.clone(), "a browser\u{7}");

    let details = listed(&owned);
    assert_eq!(
        details.len(),
        1,
        "the closure lists the program: {details:?}"
    );
    assert!(
        details[0].contains(&format!("process {}", identity.pid))
            && details[0].contains("a browser?"),
        "it is named by base name, with a printable name, and by process: {}",
        details[0]
    );
    let record = owned.record();
    assert!(
        !record.processes.contains(&identity) && record.backends.is_empty(),
        "no daemon is asked to stop it after a crash"
    );
    assert!(
        !owned.surviving().contains(&identity),
        "it is not among the processes the closure accounts for"
    );

    program.kill().expect("the test ends its own program");
    program.wait().expect("and collects it");
    assert!(
        listed(&owned).is_empty(),
        "a program that has ended is not listed as a survivor"
    );
}

/// KR-REQ-07.63: from the first external start the stored record carries one fixed statement, so a
/// closure made after a crash cannot call itself complete; the worker's own closure does not carry
/// it among what could not be established, so a live closure of a session whose program runs is not
/// made incomplete by it.
#[test]
fn the_stored_record_says_a_program_was_started_and_the_live_receipt_does_not() {
    let mut owned = owned();
    assert!(
        !owned
            .record()
            .limits
            .contains(&EXTERNAL_START_LIMIT.to_owned()),
        "a session that started nothing says nothing"
    );
    owned.begin_external().expect("room for one");
    owned.begin_external().expect("and for another");
    let stored = owned.record().limits;
    assert_eq!(
        stored
            .iter()
            .filter(|limit| limit.as_str() == EXTERNAL_START_LIMIT)
            .count(),
        1,
        "the statement is one line however many programs were started: {stored:?}"
    );
    assert!(
        !owned
            .unestablished()
            .contains(&EXTERNAL_START_LIMIT.to_owned()),
        "it is not something the live closure could not establish"
    );
    assert!(
        owned
            .surviving_resources()
            .iter()
            .all(|resource| !resource.detail.contains("only the worker that started it")),
        "the live receipt does not carry it"
    );
}

/// KR-REQ-07.63: the room is bounded, so the closure's frame is.
#[test]
fn the_programs_a_session_starts_outside_its_job_are_bounded() {
    let mut owned = owned();
    for _ in 0..MAX_EXTERNAL_RESOURCES {
        owned.begin_external().expect("room");
        // This test's own process runs throughout, so each of these still runs.
        owned.add_external(this_process(), "a program");
    }
    let refusal = owned.begin_external().expect_err("no room for another");
    assert!(refusal.contains("still run"), "{refusal}");
    assert_eq!(
        listed(&owned).len(),
        MAX_EXTERNAL_RESOURCES,
        "what was started is still listed"
    );
}
