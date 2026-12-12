//! A stopped attempt is marked in its file, and every later write of that attempt, and every
//! launch, meets the mark: the first write records nothing, an update refuses, the attempt's own
//! clear leaves the mark and only the stop's owner clears it, and a new attempt writes a file with
//! no mark.
//!
//! The writer lock belongs to one `PairedHosts` instance, so a second instance on the same folder
//! sees the mark when its own operation starts later; it is not excluded from an operation that is
//! under way. Two instances' concurrent read-modify-write is not made atomic here.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-13.12 | every test here |

use kr_client::pairing::failure::{FailureKind, PairingFailure};
use kr_client::pairing::paired::{
    AttemptKey, AttemptMode, ClearFailure, FirstWrite, PairedHost, PairedHosts, PendingAttempt,
    Resumable, StopOutcome,
};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId, InvitationId};
use kr_protocol::pairing::{NetworkConfig, ProposedGrant};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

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

fn bytes(records: &PairedHosts) -> Vec<u8> {
    std::fs::read(attempt_file(records)).expect("the attempt file")
}

/// What a launch finds, as one word.
fn standing(records: &PairedHosts) -> &'static str {
    match records.resumable_attempt() {
        Resumable::Nothing => "nothing",
        Resumable::Attempt(_) => "attempt",
        Resumable::Stopped => "stopped",
    }
}

/// Whether `answer` is the refusal of a write of a stopped attempt: the kind that says the pairing
/// did not finish, and the word that says it was stopped.
fn is_stopped_refusal(answer: &str) -> bool {
    answer.starts_with(&format!("{:?}", FailureKind::DidNotFinish)) && answer.contains("stopped")
}

/// Whether `outcome` is a durable mark of the attempt `key`.
fn marks(outcome: &StopOutcome, key: AttemptKey) -> bool {
    matches!(outcome, StopOutcome::Marked(marked) if *marked == key)
}

/// A stop of an attempt's file, as one word with what it carries: the answers tell four things
/// apart, so a case that expects one fails with the one it got.
fn stop_said(outcome: &StopOutcome) -> String {
    match outcome {
        StopOutcome::Marked(_) => "Marked".to_owned(),
        StopOutcome::Absent => "Absent".to_owned(),
        StopOutcome::Unreadable(failure) => format!("Unreadable: {failure:?}"),
        StopOutcome::NotProved { attempt, error } => {
            format!("NotProved, attempt read {}: {error:?}", attempt.is_some())
        }
    }
}

fn marked(records: &PairedHosts, attempt: &PendingAttempt) {
    records.keep_attempt(attempt).expect("the attempt is kept");
    let stopped = records.mark_stopped();
    assert!(
        marks(&stopped, attempt.key()),
        "the mark names the attempt it was made on: {}",
        stop_said(&stopped)
    );
}

/// KR-REQ-13.12: the mark keeps the attempt whole, names it, and is what a launch finds.
#[test]
fn kr_req_13_12_a_mark_keeps_the_attempt_whole_and_is_what_a_launch_finds() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    records.keep_attempt(&attempt).expect("kept");
    assert_eq!(standing(&records), "attempt", "unmarked, it is taken up");

    let first = records.mark_stopped();
    assert!(marks(&first, attempt.key()), "{}", stop_said(&first));
    assert_eq!(standing(&records), "stopped");
    assert!(
        matches!(records.waiting_attempt(), Ok(Some(each)) if each == attempt),
        "the attempt reads as it did"
    );
    let again = bytes(&records);
    let second = records.mark_stopped();
    assert!(
        marks(&second, attempt.key()),
        "a second mark says the same: {}",
        stop_said(&second)
    );
    assert_eq!(bytes(&records), again, "and changes nothing");
}

/// KR-REQ-13.12: the mark of no attempt writes nothing and says the file is absent, and the mark
/// of one that cannot be read writes nothing and says it cannot be read: the two are not told alike.
#[test]
fn kr_req_13_12_a_mark_of_an_absent_or_unreadable_file_writes_nothing_and_says_which() {
    let (_directory, records) = store();
    let absent = records.mark_stopped();
    assert!(
        matches!(absent, StopOutcome::Absent),
        "no file stands: {}",
        stop_said(&absent)
    );
    assert!(!attempt_file(&records).exists(), "no file was made");
    assert_eq!(standing(&records), "nothing");

    kr_ipc::paths::write_owner_only_file(&attempt_file(&records), b"not json").expect("written");
    let unreadable = records.mark_stopped();
    assert!(
        matches!(unreadable, StopOutcome::Unreadable(_)),
        "a file that cannot be read is not taken for an absent one: {}",
        stop_said(&unreadable)
    );
    assert_eq!(bytes(&records), b"not json", "the file is as it was");
    assert_eq!(standing(&records), "nothing", "it is no attempt to take up");
}

/// KR-REQ-13.12: a file that is absent is said absent only once the folder is flushed after it is
/// found so; a flush that fails says the absence is not proved, and a flush that works says it is.
#[test]
fn kr_req_13_12_an_absent_file_is_said_absent_only_after_a_flush() {
    let (_directory, records) = store();
    let flush = records.fail_folder_flush();
    let refused = records.mark_stopped();
    drop(flush);
    assert!(
        matches!(refused, StopOutcome::NotProved { attempt: None, .. }),
        "the absence is not proved: {}",
        stop_said(&refused)
    );
    let flushed = records.mark_stopped();
    assert!(
        matches!(flushed, StopOutcome::Absent),
        "the folder was flushed: {}",
        stop_said(&flushed)
    );
}

/// KR-REQ-13.12: a stop whose mark failed and whose removal could not be flushed leaves nothing
/// that says the stop is durable: the removal that stands is not proved, and the next call is told
/// so until a flush works.
#[test]
fn kr_req_13_12_a_stop_whose_mark_and_removal_flush_both_fail_is_not_proved() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    records.keep_attempt(&attempt).expect("kept");

    let mark = records.fail_attempt_mark();
    let unmarked = records.mark_stopped();
    drop(mark);
    assert!(
        matches!(
            &unmarked,
            StopOutcome::NotProved { attempt: Some(key), .. } if *key == attempt.key()
        ),
        "the mark failed, and the attempt that was read is named: {}",
        stop_said(&unmarked)
    );
    assert_eq!(standing(&records), "attempt", "the file is not marked");

    let flush = records.fail_folder_flush();
    assert!(
        records.clear_stopped_attempt_of(&attempt.key()).is_err(),
        "the removal's flush failed"
    );
    assert!(!attempt_file(&records).exists(), "the removal stands");
    let still = records.mark_stopped();
    drop(flush);
    assert!(
        matches!(still, StopOutcome::NotProved { attempt: None, .. }),
        "the file is gone, and its absence is not proved: {}",
        stop_said(&still)
    );
    let proved = records.mark_stopped();
    assert!(
        matches!(proved, StopOutcome::Absent),
        "a flush that works proves it: {}",
        stop_said(&proved)
    );
}

/// KR-REQ-13.12: the first write of a stopped attempt records nothing and is refused as the update
/// of one is.
#[test]
fn kr_req_13_12_the_first_write_of_a_stopped_attempt_records_nothing_and_is_refused() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    marked(&records, &attempt);
    let before = bytes(&records);

    let answer = first_answered(records.record_first(host(1), attempt.key()));
    assert!(is_stopped_refusal(&answer), "{answer}");
    assert!(listed(&records).is_empty(), "no host was recorded");
    assert_eq!(bytes(&records), before, "the file is still marked");
}

/// KR-REQ-13.12: the update of a stopped attempt refuses and leaves the file as it was.
#[test]
fn kr_req_13_12_the_update_of_a_stopped_attempt_refuses_and_leaves_the_file() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    marked(&records, &attempt);
    let before = bytes(&records);

    let mut advanced = attempt.clone();
    advanced.value_confirmed = true;
    let answer = answered(records.update_attempt(&advanced));
    assert!(is_stopped_refusal(&answer), "{answer}");
    assert_eq!(bytes(&records), before);
}

/// KR-REQ-13.12: the attempt's own clear leaves a marked file, the stop owner's clear removes a
/// marked file of its key, a removal that is lost brings the file back marked, and another
/// attempt's marked file stays.
#[test]
fn kr_req_13_12_only_the_stop_owner_clears_a_marked_file_of_its_key() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    marked(&records, &attempt);
    let marked_bytes = bytes(&records);

    let other = waiting(&host(1), 2, AttemptMode::Code).key();
    records
        .clear_attempt_of(&other)
        .expect("a clear of another key does nothing");
    records
        .clear_stopped_attempt_of(&other)
        .expect("a stop owner's clear of another key does nothing");
    assert_eq!(
        bytes(&records),
        marked_bytes,
        "another attempt's file stays"
    );

    records
        .clear_attempt_of(&attempt.key())
        .expect("an ordinary clear leaves a marked file");
    assert_eq!(bytes(&records), marked_bytes, "the mark stands");

    records
        .clear_stopped_attempt_of(&attempt.key())
        .expect("cleared");
    assert!(!attempt_file(&records).exists(), "the file and its mark go");

    // A removal that was lost: the file is back, and it is still the stopped attempt's.
    kr_ipc::paths::write_owner_only_file(&attempt_file(&records), &marked_bytes).expect("back");
    assert_eq!(standing(&records), "stopped");
}

/// KR-REQ-13.12: a second instance on the same folder obeys a mark made through the first when its
/// own operation starts, and finishes the stop by clearing the file.
#[test]
fn kr_req_13_12_a_second_instance_on_the_folder_obeys_the_mark_and_clears_it() {
    let (_directory, first) = store();
    let second = PairedHosts::open(first.directory()).expect("a second instance");
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    marked(&first, &attempt);

    assert_eq!(standing(&second), "stopped");
    let record = first_answered(second.record_first(host(1), attempt.key()));
    assert!(is_stopped_refusal(&record), "{record}");
    let mut advanced = attempt.clone();
    advanced.value_confirmed = true;
    let update = answered(second.update_attempt(&advanced));
    assert!(is_stopped_refusal(&update), "{update}");
    second
        .clear_stopped_attempt_of(&attempt.key())
        .expect("cleared");
    assert_eq!(
        standing(&first),
        "nothing",
        "the first instance sees the clear"
    );
}

/// What a build that does not know the mark reads an attempt file as.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OlderFile {
    #[allow(dead_code)]
    version: u32,
    #[allow(dead_code)]
    attempt: PendingAttempt,
}

/// KR-REQ-13.12: an unmarked file has no `stopped` member, so the bytes are the ones of before and
/// an older build reads them; a marked file holds it, an older build refuses it, and any other
/// unknown member is still refused.
#[test]
fn kr_req_13_12_only_a_mark_adds_a_member_and_an_older_reader_refuses_it() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    records.keep_attempt(&attempt).expect("kept");
    let unmarked = bytes(&records);
    assert!(
        !String::from_utf8_lossy(&unmarked).contains("stopped"),
        "an unmarked write holds no mark"
    );
    assert!(serde_json::from_slice::<OlderFile>(&unmarked).is_ok());

    let marked = records.mark_stopped();
    assert!(marks(&marked, attempt.key()), "{}", stop_said(&marked));
    let stopped = bytes(&records);
    assert!(
        String::from_utf8_lossy(&stopped).contains("\"stopped\":true"),
        "a marked write holds it"
    );
    assert!(
        serde_json::from_slice::<OlderFile>(&stopped).is_err(),
        "a build that does not know the member refuses the file"
    );

    // Any other member is still refused, whatever the mark.
    let mut value: serde_json::Value = serde_json::from_slice(&unmarked).expect("json");
    value["other"] = serde_json::Value::Bool(true);
    kr_ipc::paths::write_owner_only_file(
        &attempt_file(&records),
        &serde_json::to_vec(&value).expect("bytes"),
    )
    .expect("written");
    assert!(records.waiting_attempt().is_err());
}

/// KR-REQ-13.12: a marked file of the same invitation with another host is another attempt: the
/// first write says a newer attempt stands, the update refuses as for another, and the clear
/// leaves it.
#[test]
fn kr_req_13_12_a_marked_file_of_another_host_is_another_attempt_for_the_same_invitation() {
    let (_directory, records) = store();
    marked(&records, &waiting(&host(1), 1, AttemptMode::Code));
    let before = bytes(&records);
    let other = waiting(&host(2), 1, AttemptMode::Code);

    assert_eq!(
        first_answered(records.record_first(host(2), other.key())),
        format!("{:?}", FirstWrite::NewerAttempt)
    );
    let answer = answered(records.update_attempt(&other));
    assert!(answer.contains("another waiting attempt"), "{answer}");
    records
        .clear_attempt_of(&other.key())
        .expect("nothing to do");
    assert_eq!(bytes(&records), before, "the file is untouched");
    assert!(listed(&records).is_empty());
}

/// KR-REQ-13.12: the mark is durable once its write, directory flush included, has succeeded. A
/// flush that fails after the rename answers an error with the file already marked, and a retry
/// flushes the folder again before it says the mark stands.
#[test]
fn kr_req_13_12_a_mark_whose_flush_failed_is_confirmed_only_by_a_retry_that_flushes() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    records.keep_attempt(&attempt).expect("kept");

    let refused = kr_flush::testing::refuse_flushes_of(records.directory());
    let first = records.mark_stopped();
    assert!(
        matches!(
            &first,
            StopOutcome::NotProved { attempt: Some(key), .. } if *key == attempt.key()
        ),
        "the flush failed: {}",
        stop_said(&first)
    );
    assert_eq!(standing(&records), "stopped", "the rename had been done");
    let retry = records.mark_stopped();
    assert!(
        matches!(
            &retry,
            StopOutcome::NotProved { attempt: Some(key), .. } if *key == attempt.key()
        ),
        "the retry asks for the flush again, and it still fails: {}",
        stop_said(&retry)
    );
    drop(refused);
    let proved = records.mark_stopped();
    assert!(marks(&proved, attempt.key()), "{}", stop_said(&proved));
}

/// KR-REQ-13.12: a mark that is refused before it writes leaves the attempt unmarked and whole.
#[test]
fn kr_req_13_12_a_refused_mark_leaves_the_attempt_unmarked() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    records.keep_attempt(&attempt).expect("kept");
    let before = bytes(&records);

    let fault = records.fail_attempt_mark();
    let refused = records.mark_stopped();
    drop(fault);
    assert!(
        matches!(
            &refused,
            StopOutcome::NotProved { attempt: Some(key), .. } if *key == attempt.key()
        ),
        "the mark is refused, and the attempt that was read is named: {}",
        stop_said(&refused)
    );
    assert_eq!(bytes(&records), before);
    assert_eq!(standing(&records), "attempt");
}

/// KR-REQ-13.12: a new attempt over a marked file, even of the same invitation, writes a file with
/// no mark: no stop outlives its attempt.
#[test]
fn kr_req_13_12_a_new_attempt_over_a_marked_file_has_no_mark() {
    let (_directory, records) = store();
    let attempt = waiting(&host(1), 1, AttemptMode::Code);
    marked(&records, &attempt);

    records.keep_attempt(&attempt).expect("the retry is kept");
    assert_eq!(standing(&records), "attempt");
    assert!(!String::from_utf8_lossy(&bytes(&records)).contains("stopped"));
}

/// The state of the attempt file that a removal starts from.
fn stand(records: &PairedHosts, attempt: &PendingAttempt, file: &str) {
    match file {
        "unmarked" => records.keep_attempt(attempt).expect("the attempt is kept"),
        "stopped" => marked(records, attempt),
        _ => assert!(!attempt_file(records).exists(), "no file stands"),
    }
}

/// KR-REQ-13.12: every removal of the attempt file ends with a flush of its folder, where no mark
/// of a forgotten computer stands and where the file was already absent too. A flush that fails is
/// said, and the removal stands.
#[test]
fn kr_req_13_12_every_removal_of_the_attempt_file_ends_with_a_flush_of_its_folder() {
    type Clear = fn(&PairedHosts, &AttemptKey) -> Result<(), ClearFailure>;
    let clears: [(&str, Clear, &[&str]); 3] = [
        (
            "a clear",
            |records, _| records.clear_attempt(),
            &["unmarked", "stopped", "absent"],
        ),
        (
            "a clear of a key",
            |records, key| records.clear_attempt_of(key),
            &["unmarked", "absent"],
        ),
        (
            "the stop owner's clear",
            |records, key| records.clear_stopped_attempt_of(key),
            &["unmarked", "stopped", "absent"],
        ),
    ];
    for (name, clear, files) in clears {
        for file in files {
            let (_directory, records) = store();
            let attempt = waiting(&host(1), 1, AttemptMode::Code);
            let what = format!("{name} of a file that is {file}");

            stand(&records, &attempt, file);
            let flush = records.fail_folder_flush();
            let refused = clear(&records, &attempt.key());
            drop(flush);
            assert!(
                refused.as_ref().is_err_and(|failure| failure.removed),
                "{what}: a flush that fails is said as a removal that ran"
            );
            assert!(
                !attempt_file(&records).exists(),
                "{what}: the removal stands"
            );

            stand(&records, &attempt, file);
            clear(&records, &attempt.key()).unwrap_or_else(|failure| {
                panic!("{what}: a flush that works is no failure: {failure:?}")
            });
            assert!(!attempt_file(&records).exists(), "{what}: it is removed");
        }
    }
}

/// KR-REQ-13.12: a clear whose removal does not run says so, and leaves the file as it stood: the
/// failure is not the one of a removal that ran and whose flush failed. The removal fails for real:
/// a directory stands where the attempt file was, and the store cannot remove a file from it.
#[test]
fn kr_req_13_12_a_clear_whose_removal_does_not_run_says_the_file_was_not_removed() {
    type Clear = fn(&PairedHosts, &AttemptKey) -> Result<(), ClearFailure>;
    let clears: [(&str, Clear); 3] = [
        ("a clear", |records, _| records.clear_attempt()),
        ("a clear of a key", |records, key| {
            records.clear_attempt_of(key)
        }),
        ("the stop owner's clear", |records, key| {
            records.clear_stopped_attempt_of(key)
        }),
    ];
    for (name, clear) in clears {
        let (_directory, records) = store();
        let attempt = waiting(&host(1), 1, AttemptMode::Code);
        stand(&records, &attempt, "unmarked");
        let place = attempt_file(&records);
        std::fs::remove_file(&place).expect("the attempt file is taken away");
        std::fs::create_dir(&place).expect("a directory stands where the attempt file was");

        let refused = clear(&records, &attempt.key());
        assert!(
            refused.as_ref().is_err_and(|failure| !failure.removed),
            "{name}: a removal that did not run is not said as one that ran"
        );
        assert!(place.is_dir(), "{name}: what stands there stands as it did");

        std::fs::remove_dir(&place).expect("the place is free");
        stand(&records, &attempt, "unmarked");
        clear(&records, &attempt.key()).unwrap_or_else(|failure| {
            panic!("{name}: the clear goes through once the removal can run: {failure:?}")
        });
        assert!(!attempt_file(&records).exists(), "{name}: it is removed");
    }
}
