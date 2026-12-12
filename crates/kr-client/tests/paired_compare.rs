//! The paired-host records are compared and changed under their writer lock, and a forget says the
//! pairing is gone only once that is on disk.
//!
//! Every case that waits has a bound of its own: a hold is released by the case or by its own
//! limit, and a thread the case starts is joined with a deadline.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-13.12 | every test here |

use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use kr_client::pairing::failure::{FailureKind, PairingFailure};
use kr_client::pairing::paired::{
    AttemptKey, AttemptMode, ForgetOutcome, PairedHost, PairedHosts, PendingAttempt, Records,
};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId, InvitationId};
use kr_protocol::pairing::{NetworkConfig, ProposedGrant};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

/// How long a case waits for what must happen.
const BOUND: Duration = Duration::from_secs(30);

/// How long a case watches for what must not happen yet.
const QUIET: Duration = Duration::from_millis(400);

fn grant() -> ProposedGrant {
    ProposedGrant {
        parent_grant_id: Nullable::null(),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: [ActionRight::SessionView]
            .into_iter()
            .collect::<CanonicalSet<_>>(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: true,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::Never,
        organisation: Nullable::null(),
    }
}

/// The host numbered `byte`, whose pairing gave this device the identity numbered `byte + 1`.
fn host(byte: u8) -> PairedHost {
    let keys = DeviceKeys::generate().expect("keys").public_keys();
    PairedHost {
        host_device_id: DeviceId::new(Uuid::from_bytes([byte; 16])),
        host_key_revision: DeviceKeyRevision::new(1),
        host_endpoint_id: keys.transport,
        host_keys: keys,
        network_config: NetworkConfig::empty(),
        device_id: DeviceId::new(Uuid::from_bytes([byte + 1; 16])),
        grant_id: GrantId::new(Uuid::from_bytes([byte + 2; 16])),
        proposed_grant: grant(),
        name: Some("a host".to_owned()),
        paired_at_ms: 1_764_000_000_000,
        device_key_revision: DeviceKeyRevision::new(1),
    }
}

/// A waiting attempt with `host` for the invitation numbered `invitation`.
fn waiting(host: &PairedHost, invitation: u8) -> PendingAttempt {
    PendingAttempt {
        mode: AttemptMode::Code,
        invitation_id: InvitationId::new(Uuid::from_bytes([invitation; 16])),
        host_device_id: host.host_device_id,
        host_key_revision: host.host_key_revision,
        host_keys: host.host_keys,
        host_endpoint_id: host.host_endpoint_id,
        network_config: NetworkConfig::empty(),
        proposed_grant: grant(),
        verification_value: "f3c146fd".to_owned(),
        value_confirmed: false,
        expires_at_ms: None,
        recover_until_ms: 1,
        tries_left: None,
    }
}

fn store() -> (tempfile::TempDir, PairedHosts) {
    let directory = tempfile::tempdir().expect("a directory on the internal disk");
    let records = PairedHosts::open(directory.path().join("pairing")).expect("a store");
    (directory, records)
}

/// Runs `work` on a thread of its own, so a case can watch it from outside.
fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(work());
    });
    result
}

/// What a thread answered, waiting no longer than the bound.
fn finished<T>(result: &mpsc::Receiver<T>, what: &str) -> T {
    result
        .recv_timeout(BOUND)
        .unwrap_or_else(|_| panic!("{what} did not finish within the bound"))
}

/// What a forget answered, in words: an error, or which answer it was and what it carried.
fn said(answer: &Result<ForgetOutcome, PairingFailure>) -> String {
    match answer {
        Err(failure) => format!("an error that says nothing changed: {failure:?}"),
        Ok(ForgetOutcome::Changed) => "Changed".to_owned(),
        Ok(ForgetOutcome::Gone {
            attempt_ended,
            write_error,
        }) => format!(
            "Gone, attempt ended {}, write error {}",
            attempt_ended.is_some(),
            write_error.is_some()
        ),
        Ok(ForgetOutcome::Kept {
            attempt_ended,
            error,
        }) => format!(
            "Kept, attempt ended {}, error {:?}",
            attempt_ended.is_some(),
            error
        ),
        Ok(ForgetOutcome::Unproved {
            attempt_ended,
            error,
        }) => format!(
            "Unproved, attempt ended {}, error {:?}",
            attempt_ended.is_some(),
            error
        ),
        Ok(ForgetOutcome::Unprotected {
            attempt_ended,
            error,
        }) => format!(
            "Unprotected, attempt ended {}, error {:?}",
            attempt_ended.is_some(),
            error
        ),
    }
}

/// The two parts of a `Gone` answer, and nothing for any other answer, so that a case's own
/// assertion fails on it.
fn gone(answer: &Result<ForgetOutcome, PairingFailure>) -> (Option<AttemptKey>, Option<bool>) {
    match answer {
        Ok(ForgetOutcome::Gone {
            attempt_ended,
            write_error,
        }) => (*attempt_ended, Some(write_error.is_some())),
        _ => (None, None),
    }
}

fn attempt_file(records: &PairedHosts) -> std::path::PathBuf {
    records.directory().join("attempt.json")
}

fn hosts_file(records: &PairedHosts) -> std::path::PathBuf {
    records.directory().join("hosts.json")
}

fn listed(records: &PairedHosts) -> Vec<DeviceId> {
    records
        .list()
        .expect("readable")
        .into_iter()
        .map(|held| held.host_device_id)
        .collect()
}

/// KR-REQ-13.12: the records read as one of three states, and an empty list is not an absent file.
#[test]
fn kr_req_13_12_the_records_read_as_absent_present_or_unreadable() {
    let (_directory, records) = store();
    assert!(matches!(records.records(), Records::Absent));

    records.record(host(1)).expect("recorded");
    let Records::Present(held) = records.records() else {
        panic!("the file reads");
    };
    assert_eq!(held.len(), 1);

    records.forget(host(1).host_device_id).expect("forgotten");
    let Records::Present(held) = records.records() else {
        panic!("a file that lists no host is present");
    };
    assert!(held.is_empty());

    std::fs::write(hosts_file(&records), b"not records").expect("damaged");
    assert!(matches!(records.records(), Records::Unreadable(_)));
}

/// KR-REQ-13.12: a check that fails acts on nothing, and the check sees an unreadable file.
#[test]
fn kr_req_13_12_a_check_that_fails_acts_on_nothing_and_sees_every_state() {
    let (_directory, records) = store();
    let ran = std::cell::Cell::new(0_u32);
    let counted = || {
        ran.set(ran.get() + 1);
        Ok(())
    };

    assert!(records.act_if(|_| false, counted).is_none());
    assert_eq!(ran.get(), 0, "a failed check runs no act");

    let seen = std::cell::RefCell::new(Vec::new());
    let states = |at: &Records| {
        seen.borrow_mut().push(match at {
            Records::Absent => "absent",
            Records::Present(_) => "present",
            Records::Unreadable(_) => "unreadable",
        });
        true
    };
    assert!(records.act_if(states, counted).is_some());
    records.record(host(1)).expect("recorded");
    assert!(records.act_if(states, counted).is_some());
    std::fs::write(hosts_file(&records), b"not records").expect("damaged");
    assert!(records.act_if(states, counted).is_some());
    assert_eq!(*seen.borrow(), ["absent", "present", "unreadable"]);
    assert_eq!(ran.get(), 3);
}

/// KR-REQ-13.12: what the act answers is the answer.
#[test]
fn kr_req_13_12_an_act_that_fails_answers_its_failure() {
    let (_directory, records) = store();
    let answer = records.act_if(
        |_| true,
        || Err::<(), _>(std::io::Error::other("the removal failed")),
    );
    assert!(matches!(answer, Some(Err(_))));
}

/// KR-REQ-13.12: a final removal and a record write are serialised, whichever comes first. With the
/// removal held after its check, a record from another thread waits and lands after the removal;
/// with the record first, the check sees it and the removal does not run.
#[test]
fn kr_req_13_12_a_final_removal_and_a_record_write_are_serialised() {
    // The removal first.
    let (_directory, records) = store();
    let records = Arc::new(records);
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let held = records.hold_act_if();
    let removal = on_thread({
        let (records, order) = (Arc::clone(&records), Arc::clone(&order));
        move || {
            records.act_if(
                |at| matches!(at, Records::Absent),
                || {
                    order.lock().expect("order").push("removal");
                    Ok(())
                },
            )
        }
    });
    assert!(
        held.wait_reached(BOUND),
        "the removal reached its hold with the check true"
    );
    let write = on_thread({
        let (records, order) = (Arc::clone(&records), Arc::clone(&order));
        move || {
            let wrote = records.record(host(1));
            order.lock().expect("order").push("record");
            wrote
        }
    });
    assert!(
        write.recv_timeout(QUIET).is_err(),
        "a record write does not return while the removal holds the lock"
    );
    held.release();
    assert!(matches!(finished(&removal, "the removal"), Some(Ok(()))));
    finished(&write, "the record write").expect("recorded after the removal");
    assert_eq!(*order.lock().expect("order"), ["removal", "record"]);

    // The record first.
    let (_directory, records) = store();
    let identity = host(1).device_id;
    let names = move |at: &Records| match at {
        Records::Present(held) => held.iter().any(|record| record.device_id == identity),
        Records::Absent | Records::Unreadable(_) => false,
    };
    let ran = std::cell::Cell::new(false);
    records.record(host(1)).expect("recorded");
    let answer = records.act_if(
        |at| !names(at),
        || {
            ran.set(true);
            Ok(())
        },
    );
    assert!(answer.is_none() && !ran.get(), "the pairing is held again");
}

/// KR-REQ-13.12: a forget of a pairing that changed refuses and changes nothing, the host's record
/// and the attempt alike.
#[test]
fn kr_req_13_12_a_forget_whose_pairing_changed_refuses_and_changes_nothing() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    records.keep_attempt(&waiting(&paired, 7)).expect("kept");
    let (hosts_before, attempt_before) = (
        std::fs::read(hosts_file(&records)).expect("hosts"),
        std::fs::read(attempt_file(&records)).expect("attempt"),
    );

    let another_pairing = DeviceId::new(Uuid::from_bytes([0x77; 16]));
    let outcome = records.forget_if(paired.host_device_id, another_pairing);
    assert!(
        matches!(outcome, Ok(ForgetOutcome::Changed)),
        "{}",
        said(&outcome)
    );
    assert_eq!(
        std::fs::read(hosts_file(&records)).expect("hosts"),
        hosts_before
    );
    assert_eq!(
        std::fs::read(attempt_file(&records)).expect("attempt"),
        attempt_before
    );
}

/// KR-REQ-13.12: a forget removes the host's record and the attempt that names the host, and says
/// which attempt it ended.
#[test]
fn kr_req_13_12_a_forget_removes_the_record_and_the_attempt_that_names_the_host() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    records.record(host(5)).expect("recorded");
    let attempt = waiting(&paired, 7);
    records.keep_attempt(&attempt).expect("kept");

    let outcome = records.forget_if(paired.host_device_id, paired.device_id);
    let (ended, write_failed) = gone(&outcome);
    assert_eq!(ended, Some(attempt.key()), "{}", said(&outcome));
    assert_eq!(
        write_failed,
        Some(false),
        "nothing failed: {}",
        said(&outcome)
    );
    assert_eq!(listed(&records), [host(5).host_device_id]);
    assert!(!attempt_file(&records).exists());
}

/// KR-REQ-13.12: an attempt that names another host is left, and ends nothing.
#[test]
fn kr_req_13_12_a_forget_leaves_an_attempt_that_names_another_host() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    records.keep_attempt(&waiting(&host(5), 7)).expect("kept");

    let outcome = records.forget_if(paired.host_device_id, paired.device_id);
    let (ended, write_failed) = gone(&outcome);
    assert_eq!(
        write_failed,
        Some(false),
        "the forget finished: {}",
        said(&outcome)
    );
    assert_eq!(ended, None, "no attempt of this host ended");
    assert!(
        records
            .waiting_attempt()
            .expect("readable")
            .is_some_and(|stored| stored.host_device_id == host(5).host_device_id),
        "the other host's attempt stands"
    );
    assert!(listed(&records).is_empty());
}

/// KR-REQ-13.12: an attempt file that cannot be read does not stop the forget and is left in place.
#[test]
fn kr_req_13_12_an_unreadable_attempt_file_does_not_stop_the_forget_and_is_left_in_place() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    std::fs::create_dir(attempt_file(&records)).expect("a folder in its place");

    let outcome = records.forget_if(paired.host_device_id, paired.device_id);
    let (ended, write_failed) = gone(&outcome);
    assert_eq!(
        write_failed,
        Some(false),
        "the forget goes on: {}",
        said(&outcome)
    );
    assert_eq!(ended, None, "no attempt was read, so none ended");
    assert!(attempt_file(&records).is_dir(), "the file is left in place");
    assert!(listed(&records).is_empty());
}

/// KR-REQ-13.12: a readable attempt that cannot be removed fails the forget and changes nothing.
#[test]
fn kr_req_13_12_a_failed_removal_of_a_readable_attempt_fails_the_forget_and_changes_nothing() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    records.keep_attempt(&waiting(&paired, 7)).expect("kept");
    let (hosts_before, attempt_before) = (
        std::fs::read(hosts_file(&records)).expect("hosts"),
        std::fs::read(attempt_file(&records)).expect("attempt"),
    );

    let fault = records.fail_attempt_removal();
    let failure = match records.forget_if(paired.host_device_id, paired.device_id) {
        Err(failure) => failure,
        answer @ Ok(_) => panic!("the forget must fail, it answered {}", said(&answer)),
    };
    drop(fault);
    assert_eq!(failure.kind, FailureKind::StoreFailed);
    assert_eq!(
        std::fs::read(hosts_file(&records)).expect("hosts"),
        hosts_before
    );
    assert_eq!(
        std::fs::read(attempt_file(&records)).expect("attempt"),
        attempt_before
    );
}

/// KR-REQ-13.12: a hosts write that fails after the rename leaves the host unlisted, so the forget
/// is finished and its answer carries the error and the attempt it ended.
#[test]
fn kr_req_13_12_a_forget_whose_hosts_write_fails_after_the_rename_finishes_the_forget_and_answers_with_the_error()
 {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    let attempt = waiting(&paired, 7);
    records.keep_attempt(&attempt).expect("kept");

    let refused = kr_flush::testing::refuse_flushes_of(records.directory());
    let outcome = records.forget_if(paired.host_device_id, paired.device_id);
    drop(refused);
    let (ended, write_failed) = gone(&outcome);
    assert_eq!(ended, Some(attempt.key()), "{}", said(&outcome));
    assert_eq!(
        write_failed,
        Some(true),
        "the failed write is beside the answer: {}",
        said(&outcome)
    );
    assert!(
        listed(&records).is_empty(),
        "the renamed file no longer lists the host"
    );
    assert!(!attempt_file(&records).exists());
}

/// KR-REQ-13.12: a hosts write that fails before it writes keeps the host listed: the forget fails,
/// the answer says the attempt ended, and a second forget finishes it.
#[test]
fn kr_req_13_12_a_forget_whose_hosts_write_fails_before_the_rename_fails_and_reports_the_attempt_state()
 {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");
    let attempt = waiting(&paired, 7);
    records.keep_attempt(&attempt).expect("kept");

    let fault = records.fail_hosts_write();
    let outcome = records.forget_if(paired.host_device_id, paired.device_id);
    drop(fault);
    let Ok(ForgetOutcome::Kept {
        attempt_ended,
        error,
    }) = &outcome
    else {
        panic!(
            "the host is still listed, so the forget is Kept: {}",
            said(&outcome)
        );
    };
    assert_eq!(*attempt_ended, Some(attempt.key()));
    assert_eq!(error.kind, FailureKind::StoreFailed);
    assert_eq!(listed(&records), [paired.host_device_id]);
    assert!(!attempt_file(&records).exists(), "the attempt went first");

    let retry = records.forget_if(paired.host_device_id, paired.device_id);
    let (ended, write_failed) = gone(&retry);
    assert_eq!(write_failed, Some(false), "{}", said(&retry));
    assert_eq!(ended, None, "the retry finds no attempt");
    assert!(listed(&records).is_empty());
}

/// KR-REQ-13.12: a forget of a host with no record flushes the folder that held the attempt before
/// it says the pairing is gone. When the flush fails, the attempt's removal stands, the answer
/// carries the error, and the "nothing changed" failure is not returned after the unlink.
#[test]
fn kr_req_13_12_a_forget_with_no_record_flushes_the_folder_before_it_says_gone() {
    for with_a_hosts_file in [false, true] {
        let (_directory, records) = store();
        if with_a_hosts_file {
            records.record(host(5)).expect("another host");
        }
        let attempt = waiting(&host(1), 7);
        records.keep_attempt(&attempt).expect("kept");

        let refused = kr_flush::testing::refuse_flushes_of(records.directory());
        let outcome = records.forget_if(host(1).host_device_id, host(1).device_id);
        drop(refused);
        let (ended, write_failed) = gone(&outcome);
        assert_eq!(
            ended,
            Some(attempt.key()),
            "hosts file: {with_a_hosts_file}: {}",
            said(&outcome)
        );
        assert_eq!(
            write_failed,
            Some(true),
            "no error-free Gone before the flush, hosts file: {with_a_hosts_file}: {}",
            said(&outcome)
        );
        assert!(!attempt_file(&records).exists(), "the unlink stands");
    }
}

/// KR-REQ-13.12: a retry after a failed flush flushes again although the attempt's name is already
/// absent, and says the pairing is gone without an error only once a flush worked.
#[test]
fn kr_req_13_12_a_retry_after_a_failed_flush_flushes_again_when_the_attempt_is_already_gone() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 7);
    records.keep_attempt(&attempt).expect("kept");

    let refused = kr_flush::testing::refuse_flushes_of(records.directory());
    let first = records.forget_if(host(1).host_device_id, host(1).device_id);
    assert_eq!(
        gone(&first),
        (Some(attempt.key()), Some(true)),
        "{}",
        said(&first)
    );

    let again = records.forget_if(host(1).host_device_id, host(1).device_id);
    assert_eq!(
        gone(&again),
        (None, Some(true)),
        "the name is absent and the flush is still asked for, and still fails: {}",
        said(&again)
    );
    drop(refused);

    let last = records.forget_if(host(1).host_device_id, host(1).device_id);
    assert_eq!(
        gone(&last),
        (None, Some(false)),
        "a flush that worked: {}",
        said(&last)
    );
}
