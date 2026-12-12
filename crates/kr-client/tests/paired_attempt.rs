//! A pairing attempt is written, recorded and cleared only through its own key: a task that goes on
//! with an attempt that another invitation replaced, or that a forget ended, changes nothing.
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

use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::failure::{FailureKind, PairingFailure};
use kr_client::pairing::paired::{
    AttemptMode, FirstWrite, ForgetOutcome, PairedHost, PairedHosts, PendingAttempt, Resumable,
    StopOutcome,
};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId, InvitationId};
use kr_protocol::pairing::{NetworkConfig, ProposedGrant};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

/// How long a case waits for what must happen.
const BOUND: Duration = Duration::from_secs(30);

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

/// A waiting attempt in `mode` with `host` for the invitation numbered `invitation`.
fn waiting(host: &PairedHost, invitation: u8, mode: AttemptMode) -> PendingAttempt {
    PendingAttempt {
        mode,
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

fn attempt_file(records: &PairedHosts) -> std::path::PathBuf {
    records.directory().join("attempt.json")
}

fn listed(records: &PairedHosts) -> Vec<DeviceId> {
    records
        .list()
        .expect("readable")
        .into_iter()
        .map(|held| held.host_device_id)
        .collect()
}

/// How an act was answered: the failure's kind and its words, or that it was accepted.
fn answered(outcome: Result<(), PairingFailure>) -> String {
    match outcome {
        Ok(()) => "accepted".to_owned(),
        Err(failure) => format!("{:?}: {failure:?}", failure.kind),
    }
}

/// How the first write of an attempt was answered: what it did, or the failure's kind and its words.
fn first_answered(outcome: Result<FirstWrite, PairingFailure>) -> String {
    match outcome {
        Ok(done) => format!("{done:?}"),
        Err(failure) => format!("{:?}: {failure:?}", failure.kind),
    }
}

/// Whether `answer` is the refusal of an act on an attempt that is not the stored one: the existing
/// kind that says the pairing did not finish, words that say what was found, and no claim that the
/// pairing was ended on this device, which nothing here proves.
fn is_refusal(answer: &str, found: &str) -> bool {
    answer.starts_with(&format!("{:?}", FailureKind::DidNotFinish))
        && answer.contains(found)
        && !answer.contains("ended on this device")
}

/// KR-REQ-13.12: an older invitation's update, record and clear leave a newer attempt of the same
/// host as it is, and write no record.
#[test]
fn kr_req_13_12_an_older_invitations_update_record_and_clear_leave_a_newer_attempt_of_the_same_host()
 {
    let (_directory, records) = store();
    let paired = host(1);
    let older = waiting(&paired, 1, AttemptMode::Code);
    let newer = waiting(&paired, 2, AttemptMode::Code);
    records
        .keep_attempt(&older)
        .expect("the older attempt is kept");
    records
        .keep_attempt(&newer)
        .expect("the newer one replaces it");
    let before = std::fs::read(attempt_file(&records)).expect("the newer attempt");

    let mut advanced = older.clone();
    advanced.value_confirmed = true;
    let update = answered(records.update_attempt(&advanced));
    assert!(
        is_refusal(&update, "another waiting attempt"),
        "the older update: {update}"
    );
    let record = first_answered(records.record_first(paired.clone(), older.key()));
    assert_eq!(record, "NewerAttempt", "the older record");
    records
        .clear_attempt_of(&older.key())
        .expect("a clear of another key does nothing and is not an error");

    assert_eq!(
        std::fs::read(attempt_file(&records)).ok(),
        Some(before),
        "the newer attempt is neither rewritten nor removed"
    );
    assert!(listed(&records).is_empty(), "no host was recorded");

    // The newer attempt's own task goes on through its key.
    let mut confirmed = newer.clone();
    confirmed.value_confirmed = true;
    records
        .update_attempt(&confirmed)
        .expect("its own update is written");
    let own = first_answered(records.record_first(paired.clone(), newer.key()));
    assert_eq!(own, "Recorded", "its own record is written");
    assert_eq!(listed(&records), [paired.host_device_id]);
    records
        .clear_attempt_of(&newer.key())
        .expect("its own clear");
    assert!(!attempt_file(&records).exists(), "its own clear removes it");
}

/// KR-REQ-13.12: a task that was held before its write when a forget ended its attempt writes
/// neither the attempt nor the host afterwards, and its clear removes nothing.
#[test]
fn kr_req_13_12_a_running_attempt_cannot_update_or_record_after_the_forget() {
    for member in ["update", "record"] {
        let (_directory, records) = store();
        let records = Arc::new(records);
        let paired = host(1);
        let pending = waiting(&paired, 1, AttemptMode::Direct);
        records.keep_attempt(&pending).expect("the attempt is kept");

        let held = records.hold_before_attempt_write();
        let write = on_thread({
            let (records, pending, paired) =
                (Arc::clone(&records), pending.clone(), paired.clone());
            move || match member {
                "update" => {
                    let mut advanced = pending;
                    advanced.value_confirmed = true;
                    answered(records.update_attempt(&advanced))
                }
                _ => first_answered(records.record_first(paired, pending.key())),
            }
        });
        assert!(
            held.wait_reached(BOUND),
            "{member}: the write reached its hold, before the lock"
        );

        let outcome = records
            .forget_if(paired.host_device_id, paired.device_id)
            .expect("the forget answers");
        match outcome {
            ForgetOutcome::Gone {
                attempt_ended: Some(key),
                ..
            } => assert_eq!(
                key,
                pending.key(),
                "{member}: the forget ended this attempt"
            ),
            _ => panic!("{member}: the forget ends the attempt of the host"),
        }
        held.release();

        let late = finished(&write, "the held write");
        if member == "update" {
            assert!(
                is_refusal(&late, "no waiting attempt"),
                "{member}: the held write answered {late}"
            );
        } else {
            assert_eq!(late, "AttemptGone", "{member}: the held write answered");
        }
        assert!(
            !attempt_file(&records).exists(),
            "{member}: the attempt is not written again"
        );
        assert!(
            listed(&records).is_empty(),
            "{member}: no record of the host is written"
        );
        records
            .clear_attempt_of(&pending.key())
            .expect("a clear of an attempt that is gone is not an error");
    }
}

/// The stored attempt a case starts from: none, another attempt of the same host, or a file that
/// cannot be read. Says what the first write and the update find of it.
fn stored_as(records: &PairedHosts, paired: &PairedHost, stored: &str, mode: AttemptMode) {
    match stored {
        "none" => {}
        "another" => records
            .keep_attempt(&waiting(paired, 2, mode))
            .expect("another attempt is kept"),
        _ => {
            // The owner check must pass before the store can reject the JSON.
            let path = attempt_file(records);
            let bytes = b"this is not an attempt";
            kr_ipc::paths::write_owner_only_file(&path, bytes).expect("a damaged attempt");
            assert_eq!(
                kr_ipc::paths::read_owner_only_file(&path, 1024)
                    .expect("an owner-only file")
                    .as_deref(),
                Some(bytes.as_slice())
            );
        }
    }
}

const MALFORMED_ATTEMPT: &str =
    "the waiting attempt in attempt.json cannot be read: it is not JSON at line 1 column 2";

/// KR-REQ-13.12: the update of an attempt that is not the stored one is refused with the existing
/// kind and a detail that says what was found, in both modes and for each state of the stored
/// attempt, and writes nothing.
#[test]
fn kr_req_13_12_an_update_of_an_ended_attempt_refuses_with_the_kind_that_says_it_did_not_finish() {
    for mode in [AttemptMode::Code, AttemptMode::Direct] {
        for (stored, found) in [
            ("none", "no waiting attempt"),
            ("another", "another waiting attempt"),
            ("unreadable", "cannot be read"),
        ] {
            let (_directory, records) = store();
            let paired = host(1);
            let mine = waiting(&paired, 1, mode);
            stored_as(&records, &paired, stored, mode);
            let before = std::fs::read(attempt_file(&records)).ok();
            let what = format!("{mode:?}, stored {stored}");

            let mut advanced = mine.clone();
            advanced.value_confirmed = true;
            let update = answered(records.update_attempt(&advanced));
            assert!(is_refusal(&update, found), "{what}: update: {update}");
            if stored == "unreadable" {
                assert!(update.contains(MALFORMED_ATTEMPT), "{what}: {update}");
            }
            assert!(listed(&records).is_empty(), "{what}: no host is recorded");
            assert_eq!(
                std::fs::read(attempt_file(&records)).ok(),
                before,
                "{what}: the stored file is left as it was"
            );
        }
    }
}

/// KR-REQ-13.12: the first write of an attempt that is not the stored one records nothing and says
/// why: an attempt that is gone and one that a newer attempt replaced are answers, not failures,
/// and a stored attempt that cannot be read fails the write as the store failed, naming the file.
/// The stored file is left as it was in each.
#[test]
fn kr_req_13_12_the_first_write_of_an_ended_attempt_records_nothing_and_says_why() {
    for mode in [AttemptMode::Code, AttemptMode::Direct] {
        for stored in ["none", "another", "unreadable"] {
            let (_directory, records) = store();
            let paired = host(1);
            let mine = waiting(&paired, 1, mode);
            stored_as(&records, &paired, stored, mode);
            let before = std::fs::read(attempt_file(&records)).ok();
            let what = format!("{mode:?}, stored {stored}");

            let result = records.record_first(paired.clone(), mine.key());
            if stored == "unreadable" {
                let failure = result.as_ref().expect_err("the attempt is damaged");
                assert_eq!(failure.detail.as_str(), MALFORMED_ATTEMPT, "{what}");
            }
            let answer = first_answered(result);
            match stored {
                "none" => assert_eq!(answer, "AttemptGone", "{what}"),
                "another" => assert_eq!(answer, "NewerAttempt", "{what}"),
                _ => assert!(
                    answer.starts_with(&format!("{:?}", FailureKind::StoreFailed))
                        && answer.contains("attempt.json"),
                    "{what}: {answer}"
                ),
            }
            assert!(listed(&records).is_empty(), "{what}: no host is recorded");
            assert_eq!(
                std::fs::read(attempt_file(&records)).ok(),
                before,
                "{what}: the stored file is left as it was"
            );
        }
    }
}

/// KR-REQ-13.12: an attempt that names another host is another attempt even when it answers the
/// same invitation: its update is refused, its first write records nothing, and its clear leaves the
/// stored file as it is.
#[test]
fn kr_req_13_12_an_attempt_of_another_host_is_another_attempt_for_the_same_invitation() {
    for mode in [AttemptMode::Code, AttemptMode::Direct] {
        let (_directory, records) = store();
        let ours = host(1);
        let theirs = host(4);
        let mine = waiting(&ours, 1, mode);
        let stored = waiting(&theirs, 1, mode);
        assert_eq!(mine.invitation_id, stored.invitation_id);
        records
            .keep_attempt(&stored)
            .expect("the other host's attempt");
        let before = std::fs::read(attempt_file(&records)).expect("the stored attempt");
        let what = format!("{mode:?}");

        let mut advanced = mine.clone();
        advanced.value_confirmed = true;
        let update = answered(records.update_attempt(&advanced));
        assert!(
            is_refusal(&update, "another waiting attempt"),
            "{what}: update: {update}"
        );
        let record = first_answered(records.record_first(ours.clone(), mine.key()));
        assert_eq!(record, "NewerAttempt", "{what}: first write");
        let clear = records.clear_attempt_of(&mine.key());
        assert!(
            clear.is_ok(),
            "{what}: a clear of another key is not an error: {clear:?}"
        );

        assert_eq!(
            std::fs::read(attempt_file(&records)).expect("the stored attempt stands"),
            before,
            "{what}: the other host's attempt is neither rewritten nor removed"
        );
        assert!(listed(&records).is_empty(), "{what}: no host is recorded");

        // The stored attempt's own key goes through.
        let own = records.clear_attempt_of(&stored.key());
        assert!(own.is_ok(), "{what}: its own clear: {own:?}");
        assert!(
            !attempt_file(&records).exists(),
            "{what}: its own clear removes it"
        );
    }
}

/// KR-REQ-13.12: a clear removes a file that cannot be read, whichever clear it is, and an absent
/// file is not an error.
#[test]
fn kr_req_13_12_a_clear_removes_an_unreadable_attempt_file_and_an_absent_file_is_not_an_error() {
    let (_directory, records) = store();
    let key = waiting(&host(1), 1, AttemptMode::Code).key();

    let absent = records.clear_attempt_of(&key);
    assert!(absent.is_ok(), "an absent file is not an error: {absent:?}");

    std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
    let garbage = records.clear_attempt_of(&key);
    assert!(
        garbage.is_ok(),
        "an unreadable file is removed: {garbage:?}"
    );
    assert!(!attempt_file(&records).exists(), "the garbage is removed");

    let mut damaged = waiting(&host(1), 1, AttemptMode::Code);
    damaged.value_confirmed = true;
    records.keep_attempt(&damaged).expect("kept");
    let bytes = std::fs::read(attempt_file(&records)).expect("the attempt");
    std::fs::write(attempt_file(&records), &bytes[..bytes.len() / 2]).expect("a cut file");
    assert!(records.waiting_attempt().is_err(), "it cannot be read");
    let cut = records.clear_attempt_of(&key);
    assert!(cut.is_ok(), "a cut file is removed: {cut:?}");
    assert!(!attempt_file(&records).exists(), "the cut file is removed");
}

/// What `hosts.json` holds now, as a reader of the file sees it.
fn hosts_file(records: &PairedHosts) -> serde_json::Value {
    let bytes = std::fs::read(records.directory().join("hosts.json")).expect("the hosts file");
    serde_json::from_slice(&bytes).expect("the hosts file is JSON")
}

/// The marks that `hosts.json` holds: the identities of the computers forgotten while their attempt
/// could not be read or proved removed. A file with no mark has no member, byte for byte, and a
/// store that has no file yet, because no write of it has gone through, holds none.
fn marks(records: &PairedHosts) -> Vec<serde_json::Value> {
    if !records.directory().join("hosts.json").exists() {
        return Vec::new();
    }
    hosts_file(records)
        .get("forgotten")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The identity of `paired` as the marks hold it.
fn id_of(paired: &PairedHost) -> serde_json::Value {
    serde_json::to_value(paired.host_device_id).expect("an identity")
}

/// A forget of a listed computer whose attempt file cannot be read writes the computer's identity
/// as a mark in the same write that removes the record, and leaves the file that cannot be read.
#[test]
fn a_forget_that_cannot_read_the_attempt_writes_the_mark_with_the_removal() {
    let (_directory, records) = store();
    let paired = host(1);
    records
        .record(paired.clone())
        .expect("the host is recorded");
    std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");

    let outcome = records
        .forget_if(paired.host_device_id, paired.device_id)
        .expect("the forget answers");
    assert!(
        matches!(
            outcome,
            ForgetOutcome::Gone {
                attempt_ended: None,
                write_error: None
            }
        ),
        "the forget is done: {outcome:?}"
    );
    assert!(listed(&records).is_empty(), "the record is removed");
    assert_eq!(
        marks(&records),
        vec![id_of(&paired)],
        "the same write holds the mark"
    );
    assert!(
        attempt_file(&records).exists(),
        "a file that cannot be read stays"
    );
}

/// A forget of a computer that is not listed writes the mark too, where the attempt file cannot be
/// read, and leaves the computers that are listed.
#[test]
fn a_forget_of_a_computer_that_is_not_listed_writes_the_mark_where_the_attempt_cannot_be_read() {
    let (_directory, records) = store();
    let kept = host(5);
    let not_listed = host(1);
    records.record(kept.clone()).expect("the host is recorded");
    std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");

    let outcome = records
        .forget_if(not_listed.host_device_id, not_listed.device_id)
        .expect("the forget answers");
    assert!(
        matches!(
            outcome,
            ForgetOutcome::Gone {
                write_error: None,
                ..
            }
        ),
        "the forget is done: {outcome:?}"
    );
    assert_eq!(
        listed(&records),
        vec![kept.host_device_id],
        "the listed computer stays"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&not_listed)],
        "the computer that was not listed is marked"
    );
}

/// An attempt that reads and names the host is ended and leaves no mark, so the file holds what it
/// held before the member existed; one that names another host stays, and no mark is written.
#[test]
fn a_forget_of_a_readable_attempt_writes_no_mark_and_leaves_another_hosts_attempt() {
    let (_directory, records) = store();
    let paired = host(1);
    records
        .record(paired.clone())
        .expect("the host is recorded");
    let pending = waiting(&paired, 1, AttemptMode::Direct);
    records.keep_attempt(&pending).expect("the attempt is kept");

    let outcome = records
        .forget_if(paired.host_device_id, paired.device_id)
        .expect("the forget answers");
    match outcome {
        ForgetOutcome::Gone {
            attempt_ended: Some(key),
            write_error: None,
        } => assert_eq!(key, pending.key(), "the attempt of the host is ended"),
        _ => panic!("the forget ends the attempt of the host: {outcome:?}"),
    }
    assert!(!attempt_file(&records).exists(), "the attempt is removed");
    assert!(
        hosts_file(&records).get("forgotten").is_none(),
        "a file with no mark has no member"
    );

    let other = host(5);
    records
        .record(paired.clone())
        .expect("the host is recorded again");
    let another = waiting(&other, 2, AttemptMode::Direct);
    records.keep_attempt(&another).expect("the attempt is kept");
    records
        .forget_if(paired.host_device_id, paired.device_id)
        .expect("the forget answers");
    assert_eq!(
        records
            .waiting_attempt()
            .expect("readable")
            .map(|held| held.key()),
        Some(another.key()),
        "the attempt of another host stays"
    );
    assert!(
        hosts_file(&records).get("forgotten").is_none(),
        "no mark is written for an attempt that is another host's"
    );
}

/// An attempt of the host that is removed but whose folder flush fails is not proved removed, so the
/// computer is marked in the write that removes the record.
#[test]
fn a_forget_whose_attempt_removal_cannot_be_flushed_writes_the_mark() {
    let (_directory, records) = store();
    let paired = host(1);
    records
        .record(paired.clone())
        .expect("the host is recorded");
    let pending = waiting(&paired, 1, AttemptMode::Direct);
    records.keep_attempt(&pending).expect("the attempt is kept");

    let flush = records.fail_folder_flush();
    let outcome = records
        .forget_if(paired.host_device_id, paired.device_id)
        .expect("the forget answers");
    drop(flush);
    assert!(
        matches!(
            outcome,
            ForgetOutcome::Gone {
                attempt_ended: Some(_),
                write_error: None
            }
        ),
        "the forget is done: {outcome:?}"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&paired)],
        "a removal that is not proved durable is marked"
    );
}

/// A store that holds `forgotten`'s mark and `kept`'s record, and an attempt file that cannot be
/// read: `forgotten` was forgotten while its attempt file could not be read.
fn marked(forgotten: &PairedHost, kept: &PairedHost) -> (tempfile::TempDir, PairedHosts) {
    let (directory, records) = store();
    records.record(forgotten.clone()).expect("recorded");
    records.record(kept.clone()).expect("recorded");
    std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
    records
        .forget_if(forgotten.host_device_id, forgotten.device_id)
        .expect("the forget answers");
    assert_eq!(marks(&records), vec![id_of(forgotten)], "the mark stands");
    (directory, records)
}

/// A new attempt whose file cannot be written leaves the marks: they end only after the write.
#[test]
fn a_new_attempt_whose_file_cannot_be_written_leaves_the_marks() {
    let (forgotten, kept) = (host(1), host(5));
    let (_directory, records) = marked(&forgotten, &kept);
    std::fs::remove_file(attempt_file(&records)).expect("the file that cannot be read goes");
    std::fs::create_dir(attempt_file(&records))
        .expect("a folder stands at the attempt file's path");

    let refused = records.keep_attempt(&waiting(&host(9), 2, AttemptMode::Direct));
    assert!(refused.is_err(), "the attempt's rename fails");
    assert_eq!(marks(&records), vec![id_of(&forgotten)], "the mark stays");
}

/// The bytes of the file that keeps `pending`, as a store writes them.
fn attempt_bytes(pending: &PendingAttempt) -> Vec<u8> {
    let (_directory, scratch) = store();
    scratch.keep_attempt(pending).expect("the attempt is kept");
    std::fs::read(attempt_file(&scratch)).expect("the attempt file")
}

/// Puts the attempt `pending` in the store's attempt file, as the store keeps it: a file that only
/// its owner may touch, which the store reads. A file made with the process's own mode is refused
/// as insecure, and reads as one that cannot be read.
fn put_attempt(records: &PairedHosts, pending: &PendingAttempt) {
    kr_ipc::paths::write_owner_only_file(&attempt_file(records), &attempt_bytes(pending))
        .expect("the attempt is put in its file");
}

/// The creation of an attempt of any computer ends every mark, once its attempt write returned: the
/// attempt began after the forgets. A write of the marks' end that fails leaves them, and the keep
/// says so.
#[test]
fn a_new_attempt_ends_every_mark_once_its_file_is_written() {
    let (forgotten, kept) = (host(1), host(5));
    let (_directory, records) = marked(&forgotten, &kept);
    let fault = records.fail_hosts_write();
    let refused = records.keep_attempt(&waiting(&kept, 2, AttemptMode::Direct));
    drop(fault);
    assert!(refused.is_err(), "the keep says that the marks stay");
    assert_eq!(
        marks(&records),
        vec![id_of(&forgotten)],
        "a failed write leaves the mark"
    );

    records
        .keep_attempt(&waiting(&kept, 3, AttemptMode::Direct))
        .expect("the attempt is kept");
    assert!(
        hosts_file(&records).get("forgotten").is_none(),
        "the keep of an attempt ends every mark"
    );
    assert_eq!(
        listed(&records),
        vec![kept.host_device_id],
        "the records are as they were"
    );
}

/// Each removal of the attempt file ends every mark once the folder is flushed: the clear of the
/// task and the clear of nothing in particular. A failed flush or write leaves the marks, and the
/// clear says so.
#[test]
fn a_removal_of_the_attempt_file_ends_every_mark_after_the_flush() {
    let (forgotten, kept) = (host(1), host(5));
    let key = waiting(&kept, 2, AttemptMode::Direct).key();
    for how in ["clear", "clear of a key"] {
        let (_directory, records) = marked(&forgotten, &kept);
        let flush = records.fail_folder_flush();
        let unflushed = match how {
            "clear" => records.clear_attempt(),
            _ => records.clear_attempt_of(&key),
        };
        drop(flush);
        assert!(unflushed.is_err(), "{how}: a failed flush is said");
        assert_eq!(
            marks(&records),
            vec![id_of(&forgotten)],
            "{how}: a failed flush leaves the mark"
        );

        let write = records.fail_hosts_write();
        std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
        let unwritten = match how {
            "clear" => records.clear_attempt(),
            _ => records.clear_attempt_of(&key),
        };
        drop(write);
        assert!(unwritten.is_err(), "{how}: a failed write is said");
        assert_eq!(
            marks(&records),
            vec![id_of(&forgotten)],
            "{how}: a failed write leaves the mark"
        );

        std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
        match how {
            "clear" => records.clear_attempt(),
            _ => records.clear_attempt_of(&key),
        }
        .expect("the file is removed");
        assert!(
            hosts_file(&records).get("forgotten").is_none(),
            "{how}: the removal ends the mark"
        );
    }
}

/// A forget that removes a readable attempt of another computer durably ends the marks too: the
/// file they guarded is gone.
#[test]
fn a_forget_that_removes_an_attempt_durably_ends_the_marks_of_other_computers() {
    let (forgotten, kept) = (host(1), host(5));
    let (_directory, records) = marked(&forgotten, &kept);
    let pending = waiting(&kept, 2, AttemptMode::Direct);
    put_attempt(&records, &pending);

    records
        .forget_if(kept.host_device_id, kept.device_id)
        .expect("the forget answers");
    assert!(
        hosts_file(&records).get("forgotten").is_none(),
        "the removal of the file that the marks guarded ends them"
    );
}

/// A store that holds the mark of `forgotten`, a record of `kept`, and the readable attempt `pending`
/// of `forgotten`: the forget could not read the attempt file, which reads again now, as when a
/// task was in a write of it while the forget came.
fn marked_with_attempt(
    forgotten: &PairedHost,
    kept: &PairedHost,
    pending: &PendingAttempt,
) -> (tempfile::TempDir, PairedHosts) {
    let (directory, records) = marked(forgotten, kept);
    put_attempt(&records, pending);
    (directory, records)
}

/// A task that writes the first record of its pairing after its computer was forgotten, where the
/// forget could not end the attempt, is refused: nothing is recorded, and the clear of its own
/// attempt removes the file and, with it, the mark that guarded it.
#[test]
fn a_running_attempt_of_a_forgotten_computer_is_refused_and_its_clear_ends_the_mark() {
    let (forgotten, kept) = (host(1), host(5));
    let pending = waiting(&forgotten, 1, AttemptMode::Direct);
    let (_directory, records) = marked_with_attempt(&forgotten, &kept, &pending);

    let first = first_answered(records.record_first(forgotten.clone(), pending.key()));
    assert_eq!(first, "Forgotten", "the first write is refused");
    assert_eq!(
        listed(&records),
        vec![kept.host_device_id],
        "the computer is not recorded again"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&forgotten)],
        "the refusal itself ends nothing: the file still stands"
    );

    records
        .clear_attempt_of(&pending.key())
        .expect("the attempt's own clear");
    assert!(!attempt_file(&records).exists(), "its own clear removes it");
    assert!(
        hosts_file(&records).get("forgotten").is_none(),
        "the removal of the file ends the mark"
    );
}

/// The clear that follows a refused first write is keyed: another attempt's file stays with the
/// mark that guards it, and so does a stopped attempt's file, whose own refusal stands.
#[test]
fn the_clear_after_a_refused_first_write_leaves_another_attempt_and_a_stopped_one() {
    let (forgotten, kept) = (host(1), host(5));
    let older = waiting(&forgotten, 1, AttemptMode::Direct);
    let newer = waiting(&forgotten, 2, AttemptMode::Direct);
    let (_directory, records) = marked_with_attempt(&forgotten, &kept, &newer);

    let first = first_answered(records.record_first(forgotten.clone(), older.key()));
    assert_eq!(
        first, "NewerAttempt",
        "another attempt is not refused as forgotten"
    );
    records
        .clear_attempt_of(&older.key())
        .expect("a clear of another attempt does nothing");
    assert_eq!(
        std::fs::read(attempt_file(&records)).ok(),
        Some(attempt_bytes(&newer)),
        "the other attempt's file stands"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&forgotten)],
        "the mark stands with the file that it guards"
    );

    assert!(
        matches!(records.mark_stopped(), StopOutcome::Marked(_)),
        "the attempt is stopped"
    );
    let stopped = first_answered(records.record_first(forgotten.clone(), newer.key()));
    assert!(
        stopped.starts_with(&format!("{:?}", FailureKind::DidNotFinish)),
        "a stopped attempt keeps its own refusal: {stopped}"
    );
    records
        .clear_attempt_of(&newer.key())
        .expect("an attempt's own clear leaves the stop");
    assert!(
        attempt_file(&records).exists(),
        "only the owner of the stop clears the stopped file"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&forgotten)],
        "the mark stands with the stopped file"
    );
}

/// A forget whose write fails before its rename leaves the old file, so where the attempt could not
/// be read and no mark is on disk it answers the failure and changes nothing, listed computer or
/// not, with a file of hosts or none. The same forget whose write fails after the rename answers
/// 'gone' with the failure, and the mark stands in the new file.
#[test]
fn a_forget_answers_gone_only_where_the_file_on_disk_proves_it() {
    for (listed_computer, other_listed) in [(true, true), (false, true), (false, false)] {
        let (_directory, records) = store();
        let (paired, other) = (host(1), host(5));
        if listed_computer {
            records.record(paired.clone()).expect("recorded");
        }
        if other_listed {
            records.record(other.clone()).expect("recorded");
        }
        std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
        let what = format!("listed {listed_computer}, another listed {other_listed}");

        let fault = records.fail_hosts_write();
        let refused = records
            .forget_if(paired.host_device_id, paired.device_id)
            .expect("the forget answers");
        drop(fault);
        assert_eq!(
            matches!(refused, ForgetOutcome::Kept { .. }),
            listed_computer,
            "{what}: kept is the answer only where a read shows the computer listed: {refused:?}"
        );
        assert!(
            !matches!(refused, ForgetOutcome::Gone { .. }),
            "{what}: a write that failed before its rename proves no forget: {refused:?}"
        );
        assert_eq!(
            matches!(refused, ForgetOutcome::Unprotected { .. }),
            !listed_computer,
            "{what}: a computer that is not listed and has no mark is unprotected: {refused:?}"
        );
        assert!(marks(&records).is_empty(), "{what}: no mark is on disk");
        assert_eq!(
            listed(&records).contains(&paired.host_device_id),
            listed_computer,
            "{what}: the list is as it was"
        );

        let fault = records.fail_hosts_flush();
        let unproved = records
            .forget_if(paired.host_device_id, paired.device_id)
            .expect("the forget answers");
        drop(fault);
        assert!(
            matches!(
                unproved,
                ForgetOutcome::Gone {
                    write_error: Some(_),
                    ..
                }
            ),
            "{what}: a failure after the rename answers gone with the failure: {unproved:?}"
        );
        assert_eq!(
            marks(&records),
            vec![id_of(&paired)],
            "{what}: the new file holds the mark"
        );
        assert!(
            !listed(&records).contains(&paired.host_device_id),
            "{what}: the computer is not listed"
        );
    }
}

/// A forget of a computer that is not listed, whose attempt cannot be read and whose mark cannot be
/// written, is not answered as kept and not as gone: the list does not hold the computer, no mark
/// holds its attempt back, and the file that stands says neither.
#[test]
fn a_forget_of_an_unlisted_computer_whose_mark_cannot_be_written_is_neither_kept_nor_gone() {
    for other_listed in [true, false] {
        let (_directory, records) = store();
        let (paired, other) = (host(1), host(5));
        if other_listed {
            records.record(other).expect("recorded");
        }
        std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
        let what = format!("another listed {other_listed}");

        let fault = records.fail_hosts_write();
        let outcome = records
            .forget_if(paired.host_device_id, paired.device_id)
            .expect("the forget answers");
        drop(fault);
        assert!(
            !matches!(outcome, ForgetOutcome::Kept { .. }),
            "{what}: no read shows the computer listed: {outcome:?}"
        );
        assert!(
            !matches!(outcome, ForgetOutcome::Gone { .. }),
            "{what}: nothing holds the attempt back: {outcome:?}"
        );
        assert!(
            matches!(
                outcome,
                ForgetOutcome::Unprotected {
                    attempt_ended: None,
                    ..
                }
            ),
            "{what}: the host is absent and the mark is absent too: {outcome:?}"
        );
        assert!(marks(&records).is_empty(), "{what}: no mark is on disk");
        assert!(
            !listed(&records).contains(&paired.host_device_id),
            "{what}: the computer is not listed"
        );
        assert!(
            attempt_file(&records).exists(),
            "{what}: the attempt that could not be read stands"
        );
    }
}

/// A forget whose write fails after its rename, and whose file cannot be read again, answers that
/// the removal is not proved.
#[test]
fn a_forget_that_cannot_read_the_file_again_after_a_failed_write_is_unproved() {
    let (_directory, records) = store();
    let paired = host(1);
    records.record(paired.clone()).expect("recorded");

    let flush = records.fail_hosts_flush();
    let reread = records.fail_the_read_after_a_failed_write();
    let answered = records
        .forget_if(paired.host_device_id, paired.device_id)
        .expect("the forget answers");
    drop(reread);
    drop(flush);
    assert!(
        matches!(answered, ForgetOutcome::Unproved { .. }),
        "the removal is not proved: {answered:?}"
    );
    assert!(
        !listed(&records).contains(&paired.host_device_id),
        "the new file stands, and it does not list the host"
    );
}

/// Where the attempt of the computer was removed durably, no mark is needed: the list says all, so
/// a forget of a computer that is not listed answers 'gone' with the failure of a write that came
/// before its rename, and the marks that stood stay.
#[test]
fn a_forget_that_removed_its_attempt_durably_answers_gone_where_the_list_says_so() {
    let (forgotten, kept) = (host(1), host(5));
    let (_directory, records) = marked(&forgotten, &kept);
    let third = host(9);
    let pending = waiting(&third, 2, AttemptMode::Direct);
    put_attempt(&records, &pending);

    let fault = records.fail_hosts_write();
    let outcome = records
        .forget_if(third.host_device_id, third.device_id)
        .expect("the forget answers");
    drop(fault);
    assert!(
        matches!(
            outcome,
            ForgetOutcome::Gone {
                attempt_ended: Some(_),
                write_error: Some(_)
            }
        ),
        "the attempt is gone, and the computer is not listed: {outcome:?}"
    );
    assert_eq!(
        marks(&records),
        vec![id_of(&forgotten)],
        "the write failed, so the marks stand"
    );
}

/// The creation of an attempt reads the paired-host file first and fails where it cannot be read:
/// nothing is written, and the file of an earlier attempt stands as it was. A file that is absent
/// is no failure.
#[test]
fn the_creation_of_an_attempt_fails_where_the_paired_hosts_cannot_be_read() {
    let (_directory, records) = store();
    let paired = host(1);
    let earlier = waiting(&paired, 1, AttemptMode::Direct);
    records.keep_attempt(&earlier).expect("an earlier attempt");
    let before = std::fs::read(attempt_file(&records)).expect("the earlier attempt's file");

    std::fs::write(
        records.directory().join("hosts.json"),
        b"this is not the paired hosts",
    )
    .expect("a file that cannot be read");
    let refused = records.keep_attempt(&waiting(&paired, 2, AttemptMode::Direct));
    assert!(
        refused.is_err(),
        "the keep fails where the paired hosts cannot be read"
    );
    assert_eq!(
        std::fs::read(attempt_file(&records)).ok(),
        Some(before),
        "nothing was written: the earlier attempt's file stands"
    );

    std::fs::remove_file(records.directory().join("hosts.json")).expect("the file is removed");
    records
        .keep_attempt(&waiting(&paired, 3, AttemptMode::Direct))
        .expect("an absent file is no failure");
}

/// The writer keeps the reader's limit of 4 MiB: a file of exactly that size is written and reads,
/// and one byte more is refused, with the records as they were.
#[test]
fn the_records_are_written_up_to_the_limit_of_a_read_and_no_further() {
    const LIMIT: usize = 4 * 1024 * 1024;
    let named = |letters: usize| {
        let mut paired = host(1);
        paired.name = Some("x".repeat(letters));
        paired
    };
    let (_directory, records) = store();
    let file = records.directory().join("hosts.json");
    records
        .record(named(0))
        .expect("a record with an empty name");
    let base = usize::try_from(std::fs::metadata(&file).expect("the file").len())
        .expect("a length that fits");

    let written = records.record(named(LIMIT - base));
    assert!(
        written.is_ok(),
        "a file of exactly the limit is written: {written:?}"
    );
    assert_eq!(
        std::fs::metadata(&file).expect("the file").len(),
        u64::try_from(LIMIT).expect("a limit that fits"),
        "the file is as large as a read accepts"
    );
    assert_eq!(
        listed(&records),
        vec![host(1).host_device_id],
        "a file of that size reads"
    );

    let before = std::fs::read(&file).expect("the file");
    let refused = records.record(named(LIMIT - base + 1));
    assert!(
        refused.is_err(),
        "one byte more than a read accepts is refused"
    );
    assert_eq!(
        std::fs::read(&file).ok(),
        Some(before),
        "the records that stand are as they were"
    );
}

/// A launch ends the attempt of a computer that the file holds a mark for, as it ends a stopped one,
/// and takes up the attempt of another computer. Where the paired-host file cannot be read, the
/// attempt is taken up as before.
#[test]
fn a_launch_ends_the_attempt_of_a_marked_computer_and_takes_up_another_computers() {
    let (forgotten, kept) = (host(1), host(5));
    let pending = waiting(&forgotten, 1, AttemptMode::Direct);
    let (_directory, records) = marked_with_attempt(&forgotten, &kept, &pending);
    assert!(
        matches!(records.resumable_attempt(), Resumable::Stopped),
        "the attempt of the marked computer is ended"
    );

    let other = waiting(&kept, 2, AttemptMode::Direct);
    put_attempt(&records, &other);
    assert!(
        matches!(records.resumable_attempt(), Resumable::Attempt(_)),
        "the attempt of another computer is taken up while the mark stands"
    );

    put_attempt(&records, &pending);
    std::fs::write(
        records.directory().join("hosts.json"),
        b"this is not the paired hosts",
    )
    .expect("a file that cannot be read");
    assert!(
        matches!(records.resumable_attempt(), Resumable::Attempt(_)),
        "where the paired hosts cannot be read, the answer of before stands"
    );
}

/// A file that holds a mark and another computer keeps the mark through every write of the records
/// that is not the one that drops it: a revision raised, a name set and a record made.
#[test]
fn a_mark_survives_a_revision_a_name_and_a_record_of_another_computer() {
    let (_directory, records) = store();
    let forgotten = host(1);
    let kept = host(5);
    records.record(forgotten.clone()).expect("recorded");
    records.record(kept.clone()).expect("recorded");
    std::fs::write(attempt_file(&records), b"this is not an attempt").expect("garbage");
    records
        .forget_if(forgotten.host_device_id, forgotten.device_id)
        .expect("the forget answers");
    let marked = vec![id_of(&forgotten)];
    assert_eq!(marks(&records), marked, "the computer is marked");

    records
        .raise_revision(
            kept.host_device_id,
            kept.device_id,
            DeviceKeyRevision::new(2),
        )
        .expect("the revision is raised");
    assert_eq!(marks(&records), marked, "a raised revision keeps the mark");

    records
        .name_pairing(PairingId::of(&kept), Some("renamed".to_owned()))
        .expect("the name is set");
    assert_eq!(marks(&records), marked, "a name keeps the mark");

    records
        .record(host(9))
        .expect("another computer is recorded");
    assert_eq!(marks(&records), marked, "a record keeps the mark");
    assert_eq!(listed(&records).len(), 2, "both writes took effect");
}
