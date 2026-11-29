//! A program the worker starts outside the session's job: the closure lists it while it runs, and
//! nothing the session owns, records for a daemon to stop, or counts as accounted for names it.

use kr_protocol::error::ErrorCode;
use kr_protocol::identity::{ProcessStartIdentity, WorkerProfile};
use kr_protocol::ids::{ConnectionId, SessionId};
use kr_protocol::scalars::Uuid;
use kr_protocol::session_external::{
    MAX_EXTERNAL_ARGUMENT_BYTES, MAX_EXTERNAL_ARGUMENTS, MAX_EXTERNAL_PROGRAM_BYTES,
    SessionExternalStartParams,
};
use kr_worker::external::{admit_caller, admit_request};
use kr_worker::ownership::{
    EXTERNAL, EXTERNAL_START_LIMIT, MAX_EXTERNAL_RESOURCES, OwnedProcesses, OwnershipBoundary,
};
use kr_worker::questions::binding::{Binding, VerifiedSource};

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

fn a_caller_inside_the_session() -> Binding {
    Binding::Verified(VerifiedSource {
        process: this_process(),
        executable: None,
        session_member: true,
        ancestry: true,
        launch_channel: false,
        connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
    })
}

/// KR-REQ-07.63: the worker starts a program outside the session's job for a caller the kernel
/// found outside the session, and for nobody else.
///
/// A caller inside the session could otherwise start a replacement for itself that the job does not
/// hold. Whether the caller is inside is the kernel's answer taken before the request is read: a
/// caller inside, one whose place the kernel would not establish and one that was never bound are
/// each refused with `PERMISSION_DENIED`, and only a caller the kernel placed outside passes.
#[test]
fn only_a_caller_the_kernel_placed_outside_the_session_may_start_a_program_outside_its_job() {
    let outside = Binding::Unbound("its process is not in the session".to_owned());
    admit_caller(Some(&outside)).expect("a caller outside the session is admitted");

    let inside = a_caller_inside_the_session();
    let undetermined = Binding::Undetermined("the kernel would not name its parent".to_owned());
    for (binding, what) in [
        (Some(&inside), "a caller inside the session"),
        (Some(&undetermined), "a caller the kernel would not place"),
        (None, "a request that was never bound"),
    ] {
        let refusal = admit_caller(binding).expect_err(what);
        assert_eq!(
            refusal.code(),
            ErrorCode::PermissionDenied,
            "{what}: {refusal}"
        );
    }
}

fn asking_for(program: &str, arguments: Vec<String>) -> SessionExternalStartParams {
    SessionExternalStartParams {
        session_id: SessionId::new(kr_ipc::new_uuid()),
        program: program.to_owned(),
        arguments,
    }
}

/// KR-REQ-07.63: what the request names is bounded, and only a worker bound to the person's desktop
/// on a platform where a job holds the session starts the program.
///
/// A program that is not an absolute path, one over its bound, too many arguments and one argument
/// over its bound are `INVALID_ARGUMENT`. A request within the bounds is admitted by a desktop-bound
/// worker on Windows and refused with `UNSUPPORTED_CAPABILITY` by every other worker.
#[test]
fn the_request_for_a_program_outside_the_job_is_bounded_and_needs_a_desktop() {
    let absolute = if cfg!(windows) {
        r"C:\Windows\System32\notepad.exe"
    } else {
        "/bin/ls"
    };
    let over_a_path = format!("/{}", "p".repeat(MAX_EXTERNAL_PROGRAM_BYTES));
    for (params, what) in [
        (asking_for("notepad.exe", Vec::new()), "a relative program"),
        (
            asking_for(&over_a_path, Vec::new()),
            "a path over its bound",
        ),
        (
            asking_for(absolute, vec![String::new(); MAX_EXTERNAL_ARGUMENTS + 1]),
            "too many arguments",
        ),
        (
            asking_for(absolute, vec!["a".repeat(MAX_EXTERNAL_ARGUMENT_BYTES + 1)]),
            "an argument over its bound",
        ),
    ] {
        let refusal = admit_request(&params, WorkerProfile::DesktopBound).expect_err(what);
        assert_eq!(
            refusal.code(),
            ErrorCode::InvalidArgument,
            "{what}: {refusal}"
        );
    }

    let within = asking_for(absolute, vec!["a".repeat(MAX_EXTERNAL_ARGUMENT_BYTES)]);
    let headless = admit_request(&within, WorkerProfile::HeadlessUser)
        .expect_err("a worker with a desktop of its own refuses");
    assert_eq!(headless.code(), ErrorCode::UnsupportedCapability);
    let bound = admit_request(&within, WorkerProfile::DesktopBound);
    if cfg!(windows) {
        bound.expect("a desktop-bound worker on Windows admits a request within the bounds");
    } else {
        let refusal = bound.expect_err("no job holds a session on this platform");
        assert_eq!(refusal.code(), ErrorCode::UnsupportedCapability);
    }
}

/// KR-REQ-07.63: the name the worker answers a start with is within the bound the protocol states
/// for it, on a character boundary, and is the one the closure lists.
///
/// A Windows file name can be longer than 255 bytes in UTF-8 while it stays within the system's own
/// limit in UTF-16, so a name of two-byte characters is cut, never in the middle of one.
#[test]
fn the_name_of_a_program_is_within_the_bound_and_cut_on_a_character_boundary() {
    use kr_worker::external::base_name;
    use kr_worker::ownership::MAX_EXTERNAL_NAME_BYTES;

    let long = format!("{}.exe", "\u{e9}".repeat(200));
    assert!(
        long.len() > MAX_EXTERNAL_NAME_BYTES,
        "control: the file name is over the bound"
    );
    let program = std::path::Path::new(if cfg!(windows) {
        r"C:\Programs"
    } else {
        "/programs"
    })
    .join(&long);
    let name = base_name(&program.to_string_lossy());
    assert!(
        name.len() <= MAX_EXTERNAL_NAME_BYTES,
        "the answer holds {} bytes, over the bound of {MAX_EXTERNAL_NAME_BYTES}",
        name.len()
    );
    assert!(
        long.starts_with(&name) && !name.is_empty(),
        "the answer is the start of the file name, cut between characters"
    );
    assert_eq!(
        name.len(),
        254,
        "as many whole two-byte characters as the bound holds"
    );

    let mut owned = owned();
    owned.begin_external().expect("room for one");
    let mut child = a_program_that_runs();
    let identity = kr_ipc::identity::process_start_identity(child.id()).expect("an identity");
    owned.add_external(identity, &long);
    let listing = listed(&owned);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        listing.len(),
        1,
        "the closure lists the program once: {listing:?}"
    );
    assert!(
        listing[0].contains(&name),
        "the closure's detail names the program as the answer does: {} / {name}",
        listing[0]
    );
}
