//! Choosing a process by its number: the identity is read before and after a read of the process,
//! and the process is chosen only when both readings are one identity.
//!
//! The cases of the choice itself hand it a list of answers in place of the system, so they run on
//! every platform but Windows, whose choice reads the one handle it holds. The cases that read a
//! real process only read it, and the one that ends the child it made does so through that child's
//! own handle.

use std::process::{Child, Command, Stdio};

#[cfg(not(windows))]
use std::cell::{Cell, RefCell};
#[cfg(not(windows))]
use std::collections::VecDeque;

#[cfg(not(windows))]
use kr_ipc::error::IpcError;
use kr_ipc::identity::{Chosen, choose, process_start_identity};
#[cfg(not(windows))]
use kr_ipc::identity::{ProcessQuery, choose_with};
#[cfg(not(windows))]
use kr_protocol::identity::ProcessStartIdentity;

/// The identity of the number the cases below choose, with the given start, in this platform's
/// source. It is made, not read.
#[cfg(not(windows))]
fn identity(start: u64) -> ProcessStartIdentity {
    let own = process_start_identity(std::process::id()).expect("this process");
    ProcessStartIdentity::new(4242, own.source, start)
}

/// A query that does not answer.
#[cfg(not(windows))]
fn unanswered() -> ProcessQuery {
    ProcessQuery::CannotEstablish(IpcError::IdentityUnavailable {
        what: "process start identity",
        detail: "the system did not answer".to_owned(),
    })
}

/// What the choice says when the system does not answer.
#[cfg(not(windows))]
fn unanswered_text() -> String {
    match unanswered() {
        ProcessQuery::CannotEstablish(error) => error.to_string(),
        other => panic!("not the answer made: {other:?}"),
    }
}

/// A query that answers from a list, one answer to each call, and writes `query` to `order` at
/// each call. It answers only the number the cases choose.
#[cfg(not(windows))]
fn scripted<'a>(
    answers: Vec<ProcessQuery>,
    order: &'a RefCell<Vec<&'static str>>,
) -> impl FnMut(u32) -> ProcessQuery + 'a {
    let mut answers = VecDeque::from(answers);
    move |pid| {
        assert_eq!(pid, 4242, "the number that was chosen");
        order.borrow_mut().push("query");
        answers.pop_front().expect("no more calls than answers")
    }
}

#[cfg(not(windows))]
#[test]
fn q1_the_same_identity_twice_chooses_the_process_with_what_was_read() {
    let order = RefCell::new(Vec::new());
    let chosen = choose_with(
        4242,
        scripted(
            vec![
                ProcessQuery::Present(identity(1)),
                ProcessQuery::Present(identity(1)),
            ],
            &order,
        ),
        || Some("what was read"),
    );
    assert_eq!(
        chosen,
        Chosen::Chosen {
            identity: identity(1),
            read: "what was read"
        }
    );
}

#[cfg(not(windows))]
#[test]
fn q2_a_second_identity_with_another_start_is_a_change() {
    let order = RefCell::new(Vec::new());
    let chosen = choose_with(
        4242,
        scripted(
            vec![
                ProcessQuery::Present(identity(1)),
                ProcessQuery::Present(identity(2)),
            ],
            &order,
        ),
        || Some(()),
    );
    assert_eq!(chosen, Chosen::Changed);
}

#[cfg(not(windows))]
#[test]
fn q3_a_process_gone_at_the_second_query_is_gone() {
    let order = RefCell::new(Vec::new());
    let chosen = choose_with(
        4242,
        scripted(
            vec![ProcessQuery::Present(identity(1)), ProcessQuery::Gone],
            &order,
        ),
        || Some(()),
    );
    assert_eq!(chosen, Chosen::Gone);
}

#[cfg(not(windows))]
#[test]
fn q4_a_process_gone_at_the_first_query_is_gone_and_is_not_read() {
    let order = RefCell::new(Vec::new());
    let read = Cell::new(false);
    let chosen = choose_with(4242, scripted(vec![ProcessQuery::Gone], &order), || {
        read.set(true);
        Some(())
    });
    assert_eq!(chosen, Chosen::Gone);
    assert!(!read.get(), "a process that is gone is not read");
    assert_eq!(*order.borrow(), ["query"]);
}

#[cfg(not(windows))]
#[test]
fn q5_a_query_that_does_not_answer_is_not_established_at_either_end() {
    let order = RefCell::new(Vec::new());
    let first = choose_with(4242, scripted(vec![unanswered()], &order), || Some(()));
    assert_eq!(first, Chosen::Unestablished(unanswered_text()));
    let second = choose_with(
        4242,
        scripted(
            vec![ProcessQuery::Present(identity(1)), unanswered()],
            &order,
        ),
        || Some(()),
    );
    assert_eq!(second, Chosen::Unestablished(unanswered_text()));
}

#[cfg(not(windows))]
#[test]
fn q6_a_read_that_gives_nothing_is_no_read() {
    let order = RefCell::new(Vec::new());
    let chosen = choose_with(
        4242,
        scripted(
            vec![
                ProcessQuery::Present(identity(1)),
                ProcessQuery::Present(identity(1)),
            ],
            &order,
        ),
        || None::<()>,
    );
    assert_eq!(chosen, Chosen::NoRead);
}

#[cfg(not(windows))]
#[test]
fn q7_the_choice_asks_reads_and_asks_again_in_that_order() {
    let order = RefCell::new(Vec::new());
    let chosen = choose_with(
        4242,
        scripted(
            vec![
                ProcessQuery::Present(identity(1)),
                ProcessQuery::Present(identity(1)),
            ],
            &order,
        ),
        || {
            order.borrow_mut().push("read");
            Some(())
        },
    );
    assert!(matches!(chosen, Chosen::Chosen { .. }));
    assert_eq!(*order.borrow(), ["query", "read", "query"]);
}

/// A process that runs until it is ended.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn sleeper() -> Child {
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 600"]);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let root = std::env::var_os("SystemRoot").expect("the system directory");
        let mut command = Command::new(
            std::path::Path::new(&root)
                .join("System32")
                .join("PING.EXE"),
        );
        command.args(["-n", "600", "127.0.0.1"]);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts the process")
}

/// A child this test made that is ended when the case ends, whatever the case did.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
struct Reaped(Child);

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reads two real processes: a child the case made is chosen, with the identity that is read for
/// it, then the case ends that child through its own handle, and a number no process holds any
/// more is gone. The only end of a process here is the child handle's own end of its child (the
/// standard library signals the child by its number when it has no handle of another kind); the
/// child is the case's own and not yet collected, and no number is given to the signal door.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn q8_a_running_child_is_chosen_and_a_number_no_process_holds_is_gone() {
    let mut child = Reaped(sleeper());
    let number = child.0.id();
    let chosen = choose(number, || Some(7));
    let Chosen::Chosen { identity, read } = chosen else {
        panic!("a running child is chosen: {chosen:?}");
    };
    assert_eq!(read, 7);
    assert_eq!(
        identity,
        process_start_identity(number).expect("the child's identity")
    );
    child.0.kill().expect("ends the child");
    child.0.wait().expect("collects the child");
    assert_eq!(choose(number, || Some(7)), Chosen::Gone);
}

/// A child that has ended and has not been collected is gone, through the read of whether it has
/// exited: its handle is still held, so the system still describes it.
#[cfg(windows)]
#[test]
fn q9_an_ended_child_that_was_not_collected_is_gone() {
    let mut child = Command::new("cmd")
        .args(["/c", "exit", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts the process");
    let started = std::time::Instant::now();
    while child.try_wait().expect("asks the child").is_none() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the child never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(choose(child.id(), || Some(7)), Chosen::Gone);
}
