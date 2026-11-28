//! The allocation of a change-set version: its number, its date and its storage.
//!
//! Two captures and a derive of one change set run in every order their steps can take. Each is
//! held where it is about to take its number and its date while the others run, the clock rises or
//! steps back between the steps, a call fails after its number is taken, or the newest version is
//! deleted between two of them. After every step the dates of the retained versions never fall as
//! their numbers rise, and the counter is one above the highest number ever stored: no number is
//! taken without its version. A call that commits takes the number one above the highest handed
//! out so far, so no number is used twice, also after the newest version is deleted (KR-REQ-14.31).

#![cfg(not(windows))]

mod support;

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use kr_changeset::binding;
use kr_changeset::capture::CaptureRequest;
use kr_changeset::materialise::{self, Outputs, RunReport};
use kr_changeset::service::CaptureOrder;
use kr_changeset::store::{DatesProbe, DatesSnapshot, StillAdmitted};
use kr_changeset::{ChangeSetError, ChangeSetService};
use kr_protocol::changeset::{
    ChangeSetVersionRecord, ExecutionReceipt, FileGrant, MaterialisationPurpose, OutputReference,
    Provenance, ToolIdentity, VersionRef,
};
use kr_protocol::ids::{ChangeSetId, ChangeSetVersion, WorkspaceId};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};
use rusqlite::{Connection, params};

use support::{Fixture, include_everything, ordinary_repository, provenance, reference};

/// A call held at the point where it is about to take its number and its date.
struct Gate {
    arrived: Sender<()>,
    release: Receiver<()>,
}

thread_local! {
    static GATE: RefCell<Option<Gate>> = const { RefCell::new(None) };
}

/// Holds the calling thread, once, when it has a gate; every other thread runs on.
fn park() {
    let gate = GATE.with(|gate| gate.borrow_mut().take());
    if let Some(gate) = gate {
        gate.arrived
            .send(())
            .expect("the test is waiting for the call");
        gate.release.recv().expect("the test releases the call");
    }
}

/// A run that started before this moment and ended at it.
fn report() -> RunReport {
    let ended = kr_ipc::now_ms();
    RunReport {
        command: "cargo test --workspace".to_owned(),
        profile: "the project's own test profile".to_owned(),
        tool: ToolIdentity {
            name: "cargo".to_owned(),
            version: "1.97.1".to_owned(),
        },
        receipt: ExecutionReceipt {
            started_at_ms: TimestampMs::new(ended.get().saturating_sub(60_000)),
            ended_at_ms: ended,
            exit_status: Nullable(Some(U64::new(0))),
            stopped: false,
            detail: "every test passed".to_owned(),
        },
        outputs: vec![OutputReference {
            label: "the test log".to_owned(),
            digest: kr_changeset::objects::digest_of(b"the log"),
            byte_len: U64::new(7),
            kind: "log".to_owned(),
        }],
    }
}

/// Captures one version of a workspace into a change set, or into a new one.
fn capture_into(
    fixture: &Fixture,
    workspace_id: WorkspaceId,
    change_set_id: Option<ChangeSetId>,
    derived_from: Option<VersionRef>,
) -> kr_changeset::Result<ChangeSetVersionRecord> {
    capture_held_by(fixture, workspace_id, change_set_id, derived_from, None)
}

/// Captures one version under an authority that is asked inside the transaction that stores it.
fn capture_held_by(
    fixture: &Fixture,
    workspace_id: WorkspaceId,
    change_set_id: Option<ChangeSetId>,
    derived_from: Option<VersionRef>,
    admitted: Option<&dyn StillAdmitted>,
) -> kr_changeset::Result<ChangeSetVersionRecord> {
    let policy = include_everything();
    let grant = FileGrant::default();
    let order = CaptureOrder {
        workspace_id,
        change_set_id,
        label: "the work",
        request: CaptureRequest {
            policy: &policy,
            grant: &grant,
            quiescence_declared: false,
            required_consistency: None,
            quiescence: None,
        },
        pin: false,
        provenance: Provenance {
            derived_from: Nullable(derived_from),
            ..provenance()
        },
        admitted,
        caller: None,
    };
    fixture.service().capture(&order).map(|(record, _)| record)
}

/// A version number that no change set of these tests ever reaches.
fn a_version_that_is_not_there(change_set_id: ChangeSetId) -> VersionRef {
    VersionRef {
        change_set_id,
        version: ChangeSetVersion::new(999_999),
    }
}

/// KR-REQ-14.31: a capture that fails after its number is taken leaves no gap, and the next
/// capture takes the same number.
#[test]
fn a_capture_that_fails_after_its_number_is_taken_leaves_no_gap() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "no-gap");
    support::write(&path, "README.md", "one\n");
    let workspace = fixture.workspace("no-gap");
    let first = capture_into(&fixture, workspace, None, None).expect("a first version");
    let change_set_id = first.change_set_id;
    assert_eq!(first.version.get(), 1);

    // The version names a parent that is not there, so the store refuses it as it stores it.
    let refusal = capture_into(
        &fixture,
        workspace,
        Some(change_set_id),
        Some(a_version_that_is_not_there(change_set_id)),
    )
    .expect_err("a version derived from nothing is refused");
    assert!(
        matches!(refusal, ChangeSetError::UnknownVersion { .. }),
        "the refusal names the missing parent: {refusal}"
    );
    let second = capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect("the capture that follows the refusal");
    assert_eq!(
        second.version.get(),
        2,
        "the refused capture took no number the next one has to skip"
    );

    // The record of the version cannot be built, after the capture has read the tree.
    fixture.service().fail_next_record();
    capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect_err("a version whose record is not built is refused");
    let third = capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect("the capture that follows the second refusal");
    assert_eq!(
        third.version.get(),
        3,
        "the second refused capture took no number either"
    );
    assert_eq!(
        fixture
            .service()
            .counter(change_set_id)
            .expect("the counter reads"),
        Some(4),
        "the counter is one above the highest number a version holds"
    );
}

/// What a schedule does besides running the three calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    /// Every call commits and the clock rises between the steps.
    Rising,
    /// Every call commits and the clock steps back at every step.
    SteppingBack,
    /// The call that is held first fails after its number is taken, while its record is built.
    FailingToBuild,
    /// The first capture to be held names a parent that is not there, so its insert is refused.
    FailingToStore,
    /// After every call that commits, the newest version is deleted when nothing holds it.
    DeletingTheNewest,
}

/// One step of a schedule: the call (0 and 1 are captures, 2 is a derive) and whether it is the
/// step that takes its number, as opposed to the one that reaches the point just before.
type Step = (usize, bool);

/// Every order in which three calls can take their two steps each, a call's first step before its
/// second.
fn schedules() -> Vec<Vec<Step>> {
    fn walk(taken: [u8; 3], now: &mut Vec<Step>, all: &mut Vec<Vec<Step>>) {
        if now.len() == 6 {
            all.push(now.clone());
            return;
        }
        for call in 0..3 {
            if taken[call] < 2 {
                let mut next = taken;
                next[call] += 1;
                now.push((call, taken[call] == 1));
                walk(next, now, all);
                now.pop();
            }
        }
    }
    let mut all = Vec::new();
    walk([0; 3], &mut Vec::new(), &mut all);
    all
}

/// How many schedules share one change set before the next gets a change set of its own, so that a
/// read of the versions stays short.
const SCHEDULES_PER_CHANGE_SET: usize = 30;

/// The newest version of a change set, when something holds nothing against deleting it.
fn delete_the_newest(service: &ChangeSetService, change_set_id: ChangeSetId) {
    let newest = service
        .versions(change_set_id)
        .expect("the versions read")
        .last()
        .map(|summary| summary.version)
        .expect("a change set holds a version");
    if let Err(refusal) = service.delete_version(change_set_id, newest, None)
        && !matches!(refusal, ChangeSetError::WrongState { .. })
    {
        panic!("only a version that something holds is kept: {refusal}");
    }
}

/// How many orders three calls of two steps each can take: 6 steps in turn, a call's two steps
/// alike, 6! / (2! * 2! * 2!).
const ORDERS: usize = 90;

/// Runs every schedule of three calls of one change set, under one variant, and returns how many
/// schedules it ran with the first thing that went against the claim, once the schedule it
/// happened in has ended.
fn explore(variant: Variant) -> (usize, Option<String>) {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "interleaved");
    support::write(&path, "README.md", "one\n");
    let workspace = fixture.workspace("interleaved");
    let service = fixture.service();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    service.inject_clock(Some(Arc::new({
        let clock = Arc::clone(&clock);
        move || TimestampMs::new(clock.load(Ordering::SeqCst))
    })));
    service.inject_park(Some(Arc::new(park)));

    let mut change_set_id = None;
    let mut first = None;
    let mut highest = 0_u64;
    let mut violation = None;
    let mut ran = 0;
    for (index, schedule) in schedules().into_iter().enumerate() {
        if index % SCHEDULES_PER_CHANGE_SET == 0 {
            let record =
                capture_into(&fixture, workspace, None, None).expect("a change set of its own");
            change_set_id = Some(record.change_set_id);
            highest = record.version.get();
            first = Some(record);
        }
        let change_set_id = change_set_id.expect("a change set");
        let first = first.clone().expect("a first version");

        // The call that derives records a result for a copy of the first version that was
        // changed, which makes the version it derives.
        let made = materialise::materialise(
            service,
            reference(&first),
            MaterialisationPurpose::Test,
            "the copy",
            None,
        )
        .expect("the first version is materialised");
        std::fs::write(
            Path::new(&made.directory_path).join("src/lib.rs"),
            format!("pub fn answer() -> u32 {{ {index} }}\n").as_bytes(),
        )
        .expect("the run edits its copy");
        let binding = binding::bind_run(service, made.materialisation_id, &Outputs::none());

        // The call that fails is the first one held; for a failing store it is the first capture.
        let held_order: Vec<usize> = schedule
            .iter()
            .filter(|(_, takes)| !takes)
            .map(|(call, _)| *call)
            .collect();
        let failing = match variant {
            Variant::FailingToBuild => held_order.first().copied(),
            Variant::FailingToStore => held_order.iter().copied().find(|call| *call < 2),
            _ => None,
        };

        // A schedule's clock spans 100, so the next schedule starts above where this one ended: only
        // an order of the calls inside a schedule can put a later number under an earlier date.
        let base = 1_000_000 + 100 * index as u64;
        std::thread::scope(|scope| {
            let mut parked: [Option<Sender<()>>; 3] = [None, None, None];
            let mut calls = [None, None, None];
            for (position, (call, takes)) in schedule.iter().copied().enumerate() {
                let at = position as u64;
                clock.store(
                    if variant == Variant::SteppingBack {
                        base + 100 - 10 * at
                    } else {
                        base + 10 * at
                    },
                    Ordering::SeqCst,
                );
                if !takes {
                    let (arrived_sender, arrived) = channel();
                    let (release_sender, release) = channel();
                    let (fixture, binding, made) = (&fixture, &binding, &made);
                    let parent = (failing == Some(call) && variant == Variant::FailingToStore)
                        .then(|| a_version_that_is_not_there(change_set_id));
                    calls[call] = Some(scope.spawn(move || {
                        GATE.with(|gate| {
                            *gate.borrow_mut() = Some(Gate {
                                arrived: arrived_sender,
                                release,
                            });
                        });
                        if call < 2 {
                            capture_into(fixture, workspace, Some(change_set_id), parent)
                                .map(|record| record.version.get())
                                .map_err(|error| error.to_string())
                        } else {
                            materialise::record_result(
                                fixture.service(),
                                made.materialisation_id,
                                &report(),
                                &Outputs::none(),
                                binding,
                            )
                            .map_err(|error| error.to_string())
                            .and_then(|recorded| {
                                let Nullable(Some(derived)) =
                                    recorded.result.derived_output_version
                                else {
                                    return Err("a changed copy derives a version".to_owned());
                                };
                                Ok(derived.version.get())
                            })
                        }
                    }));
                    arrived
                        .recv()
                        .unwrap_or_else(|_| panic!("call {call} reached the point it is held at"));
                    parked[call] = Some(release_sender);
                    continue;
                }
                if failing == Some(call) && variant == Variant::FailingToBuild {
                    service.fail_next_record();
                }
                parked[call]
                    .take()
                    .expect("the call was held")
                    .send(())
                    .expect("the call is waiting");
                let outcome = calls[call]
                    .take()
                    .expect("the call was started")
                    .join()
                    .expect("the call did not panic");
                match (failing == Some(call), outcome) {
                    (false, Ok(version)) => {
                        if version != highest + 1 {
                            violation.get_or_insert_with(|| {
                                format!(
                                    "call {call} of schedule {schedule:?} under {variant:?} took \
                                     number {version} and the highest number handed out was \
                                     {highest}"
                                )
                            });
                        }
                        highest = highest.max(version);
                    }
                    (true, Err(_)) => {}
                    (failing, outcome) => {
                        violation.get_or_insert_with(|| {
                            format!(
                                "call {call} of schedule {schedule:?} under {variant:?}: failing \
                                 {failing}, answered {outcome:?}"
                            )
                        });
                    }
                }
                if variant == Variant::DeletingTheNewest {
                    delete_the_newest(service, change_set_id);
                }
                let rows = service.versions(change_set_id).expect("the versions read");
                if let Some(pair) = rows
                    .windows(2)
                    .find(|pair| pair[0].captured_at_ms > pair[1].captured_at_ms)
                {
                    violation.get_or_insert_with(|| {
                        format!(
                            "version {} is dated {} and the version {} above it {}, after step \
                             {position} of schedule {schedule:?} under {variant:?}",
                            pair[0].version.get(),
                            pair[0].captured_at_ms.get(),
                            pair[1].version.get(),
                            pair[1].captured_at_ms.get(),
                        )
                    });
                }
                let counter = service.counter(change_set_id).expect("the counter reads");
                if counter != Some(highest + 1) {
                    violation.get_or_insert_with(|| {
                        format!(
                            "the counter is {counter:?} and the highest number stored {highest}, \
                             after step {position} of schedule {schedule:?} under {variant:?}"
                        )
                    });
                }
            }
        });
        ran += 1;
        if violation.is_some() {
            return (ran, violation);
        }
    }
    (ran, None)
}

/// Every order of two captures and a derive, with the clock rising between the steps.
#[test]
fn dates_follow_numbers_in_every_order_of_two_captures_and_a_derive() {
    assert_eq!(explore(Variant::Rising), (ORDERS, None));
}

/// The same orders with the clock stepping back at every step.
#[test]
fn dates_follow_numbers_when_the_clock_steps_back_at_every_step() {
    assert_eq!(explore(Variant::SteppingBack), (ORDERS, None));
}

/// The same orders with the call held first failing after its number is taken.
#[test]
fn a_call_that_fails_to_build_its_record_takes_no_number_in_any_order() {
    assert_eq!(explore(Variant::FailingToBuild), (ORDERS, None));
}

/// The same orders with the first capture refused by the store for a parent that is not there.
#[test]
fn a_capture_the_store_refuses_takes_no_number_in_any_order() {
    assert_eq!(explore(Variant::FailingToStore), (ORDERS, None));
}

/// The same orders with the newest version deleted after each call that commits: a number that a
/// later call takes again after its version was deleted is a violation.
#[test]
fn dates_follow_numbers_when_the_newest_version_is_deleted_between_calls() {
    assert_eq!(explore(Variant::DeletingTheNewest), (ORDERS, None));
}

/// The retained versions of a change set with their dates, and the counter, as a reader sees them.
fn rows_of(fixture: &Fixture, change_set_id: ChangeSetId) -> DatesSnapshot {
    let service = fixture.service();
    let list: Vec<(u64, u64)> = service
        .versions(change_set_id)
        .expect("the versions read")
        .iter()
        .map(|summary| (summary.version.get(), summary.captured_at_ms.get()))
        .collect();
    DatesSnapshot {
        next_version: service
            .counter(change_set_id)
            .expect("the counter reads")
            .expect("the change set is there"),
        retained: list.len() as u64,
        list,
    }
}

/// The list of dates the store holds for a change set, when it holds one, and the rows it is
/// derived from.
fn list_and_rows(
    fixture: &Fixture,
    change_set_id: ChangeSetId,
) -> (Option<DatesSnapshot>, DatesSnapshot) {
    (
        fixture
            .service()
            .dates_snapshot(change_set_id)
            .expect("the list reads"),
        rows_of(fixture, change_set_id),
    )
}

/// What a second connection does that moves a change set's counter and its count: it stores a
/// copy of one version under the next number and moves the counter on.
fn another_writer_stores_a_copy(journal: &Connection, change_set_id: ChangeSetId, copy_of: u64) {
    let key = change_set_id.get().as_bytes().to_vec();
    let number: i64 = journal
        .query_row(
            "SELECT next_version FROM change_sets WHERE change_set_id = ?1",
            params![key],
            |row| row.get(0),
        )
        .expect("the counter reads");
    journal
        .execute(
            "INSERT INTO versions
               (change_set_id, version, content_digest, consistency, base_revision,
                derived_from, record, manifest, captured_at_ms)
             SELECT change_set_id, ?2, content_digest, consistency, base_revision,
                    derived_from, record, manifest, captured_at_ms
               FROM versions WHERE change_set_id = ?1 AND version = ?3",
            params![key, number, copy_of as i64],
        )
        .expect("a copy is stored");
    journal
        .execute(
            "UPDATE change_sets SET next_version = ?2 WHERE change_set_id = ?1",
            params![key, number + 1],
        )
        .expect("the counter moves on");
}

/// A change set with one version, in a host whose service counts what its dates do.
fn a_change_set_with_one_version(
    name: &str,
) -> (Fixture, WorkspaceId, ChangeSetId, Arc<DatesProbe>) {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), name);
    support::write(&path, "README.md", "one\n");
    let workspace = fixture.workspace(name);
    let probe = Arc::new(DatesProbe::default());
    fixture.service().inject_probe(Some(Arc::clone(&probe)));
    let first = capture_into(&fixture, workspace, None, None).expect("a first version");
    (fixture, workspace, first.change_set_id, probe)
}

/// The derived list of a change set's dates equals its rows after every insert, failure and
/// delete.
#[test]
fn the_derived_dates_equal_the_rows_after_every_insert_failure_and_delete() {
    let (fixture, workspace, change_set_id, _probe) = a_change_set_with_one_version("equal");
    let service = fixture.service();
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the first version"
    );
    for round in 2..=4 {
        capture_into(&fixture, workspace, Some(change_set_id), None).expect("a version");
        let (list, rows) = list_and_rows(&fixture, change_set_id);
        assert_eq!(
            list,
            Some(rows),
            "the list of dates equals the rows after version {round}"
        );
    }

    capture_into(
        &fixture,
        workspace,
        Some(change_set_id),
        Some(a_version_that_is_not_there(change_set_id)),
    )
    .expect_err("a version derived from nothing is refused");
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert!(
        list.is_none_or(|list| list == rows),
        "a list that is kept equals the rows after a refused insert"
    );
    service.fail_next_record();
    capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect_err("a version whose record is not built is refused");
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert!(
        list.is_none_or(|list| list == rows),
        "a list that is kept equals the rows after a refused record"
    );
    capture_into(&fixture, workspace, Some(change_set_id), None).expect("a version");
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the version that follows"
    );

    service
        .delete_version(change_set_id, ChangeSetVersion::new(5), None)
        .expect("nothing holds the newest");
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the newest is deleted"
    );
    service
        .delete_version(change_set_id, ChangeSetVersion::new(1), None)
        .expect("nothing holds the oldest");
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the oldest is deleted"
    );
}

/// A write through another connection makes the next call build the list again, and only that.
#[test]
fn a_second_connection_s_write_makes_the_next_call_rebuild_the_list() {
    let (fixture, workspace, change_set_id, probe) = a_change_set_with_one_version("second");
    capture_into(&fixture, workspace, Some(change_set_id), None).expect("a second version");
    assert_eq!(
        probe.scans.load(Ordering::SeqCst),
        1,
        "the list was built when the change set was first used, and the inserts kept it in step"
    );

    // A call reaches this point once for each attempt it makes, after the list is made current.
    let attempts = Arc::new(AtomicU64::new(0));
    fixture.service().inject_between(Some(Box::new({
        let attempts = Arc::clone(&attempts);
        move || {
            attempts.fetch_add(1, Ordering::SeqCst);
        }
    })));

    // Another writer deletes a version: the count moves and the counter does not.
    let journal = fixture.changeset_journal();
    let key = change_set_id.get().as_bytes().to_vec();
    for statement in [
        "DELETE FROM version_objects WHERE change_set_id = ?1 AND version = 1",
        "DELETE FROM versions WHERE change_set_id = ?1 AND version = 1",
    ] {
        journal
            .execute(statement, params![key])
            .expect("the other writer deletes");
    }
    capture_into(&fixture, workspace, Some(change_set_id), None).expect("a version");
    assert_eq!(probe.scans.load(Ordering::SeqCst), 2, "the delete was seen");
    assert_eq!(
        attempts.swap(0, Ordering::SeqCst),
        1,
        "the delete was seen before the transaction opened, so the call took one attempt"
    );
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the rebuild"
    );

    // Another writer stores a version: the counter and the count both move.
    another_writer_stores_a_copy(&journal, change_set_id, 2);
    let next = capture_into(&fixture, workspace, Some(change_set_id), None).expect("a version");
    assert_eq!(probe.scans.load(Ordering::SeqCst), 3, "the insert was seen");
    assert_eq!(
        attempts.swap(0, Ordering::SeqCst),
        1,
        "the insert was seen before the transaction opened, so the call took one attempt"
    );
    assert_eq!(
        next.version.get(),
        5,
        "the number the other writer took is not handed out again"
    );
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the second rebuild"
    );
}

/// A pair that moves between the build of the list and the transaction ends the attempt with
/// nothing written, and the call goes again and commits.
#[test]
fn a_pair_that_moves_before_the_transaction_ends_the_attempt_and_the_call_goes_again() {
    let (fixture, workspace, change_set_id, probe) = a_change_set_with_one_version("moves");
    let tries = Arc::new(AtomicU64::new(0));
    fixture.service().inject_between(Some(Box::new({
        let (tries, journal) = (Arc::clone(&tries), fixture.changeset_journal());
        move || {
            if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                another_writer_stores_a_copy(&journal, change_set_id, 1);
            }
        }
    })));
    let stored = capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect("the call goes again and commits");
    assert_eq!(
        tries.load(Ordering::SeqCst),
        2,
        "the first attempt met a moved pair and the second committed"
    );
    assert_eq!(
        probe.scans.load(Ordering::SeqCst),
        2,
        "the list was built when the change set was first used and again after the pair moved"
    );
    assert_eq!(
        stored.version.get(),
        3,
        "the number the other writer took is not handed out again"
    );
    let (list, rows) = list_and_rows(&fixture, change_set_id);
    assert_eq!(
        list,
        Some(rows),
        "the list of dates equals the rows after the retry"
    );
}

/// A call that finds the pair moved on every attempt is refused, and stores nothing.
#[test]
fn a_call_that_finds_the_pair_moved_every_time_is_refused_and_stores_nothing() {
    let (fixture, workspace, change_set_id, _probe) = a_change_set_with_one_version("refused");
    let tries = Arc::new(AtomicU64::new(0));
    fixture.service().inject_between(Some(Box::new({
        let (tries, journal) = (Arc::clone(&tries), fixture.changeset_journal());
        move || {
            tries.fetch_add(1, Ordering::SeqCst);
            another_writer_stores_a_copy(&journal, change_set_id, 1);
        }
    })));
    let refusal = capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect_err("a call whose pair never holds still is refused");
    assert_eq!(tries.load(Ordering::SeqCst), 4, "the call tried four times");
    assert!(
        matches!(refusal, ChangeSetError::StoreUnavailable { .. }),
        "the refusal says the store was not available to the call: {refusal}"
    );
    let rows = rows_of(&fixture, change_set_id);
    assert_eq!(
        rows.retained, 5,
        "the first version and the four copies the other writer stored: nothing of this call"
    );
    assert_eq!(
        rows.next_version, 6,
        "the counter is one above the highest number stored"
    );

    fixture.service().inject_between(None);
    let next = capture_into(&fixture, workspace, Some(change_set_id), None)
        .expect("the call that finds the pair still");
    assert_eq!(next.version.get(), 6);
}

/// What the list asks of the authority a call arrived under: nothing runs inside its hold.
struct Watch {
    probe: Arc<DatesProbe>,
    holds: AtomicU64,
    builds_inside: AtomicU64,
}

impl StillAdmitted for Watch {
    fn hold(
        &self,
        effect: &mut dyn FnMut() -> kr_changeset::Result<()>,
    ) -> kr_changeset::Result<()> {
        self.holds.fetch_add(1, Ordering::SeqCst);
        let before = self.probe.scans.load(Ordering::SeqCst);
        let outcome = effect();
        self.builds_inside.fetch_add(
            self.probe.scans.load(Ordering::SeqCst) - before,
            Ordering::SeqCst,
        );
        outcome
    }
}

/// The list is built outside the authority's hold, before the transaction opens.
#[test]
fn the_list_is_built_outside_the_authority_s_hold() {
    let (fixture, workspace, change_set_id, probe) = a_change_set_with_one_version("outside");
    let watch = Watch {
        probe: Arc::clone(&probe),
        holds: AtomicU64::new(0),
        builds_inside: AtomicU64::new(0),
    };
    capture_held_by(&fixture, workspace, Some(change_set_id), None, Some(&watch))
        .expect("a version under an authority");

    // Another writer deletes a version, so the call that follows has to build the list again.
    let journal = fixture.changeset_journal();
    let key = change_set_id.get().as_bytes().to_vec();
    for statement in [
        "DELETE FROM version_objects WHERE change_set_id = ?1 AND version = 1",
        "DELETE FROM versions WHERE change_set_id = ?1 AND version = 1",
    ] {
        journal
            .execute(statement, params![key])
            .expect("the other writer deletes");
    }
    capture_held_by(&fixture, workspace, Some(change_set_id), None, Some(&watch))
        .expect("a version under an authority");
    assert_eq!(
        probe.scans.load(Ordering::SeqCst),
        2,
        "the list was built, and built again after the other writer's delete"
    );
    assert!(
        watch.holds.load(Ordering::SeqCst) >= 2,
        "each call held the authority around its writes"
    );
    assert_eq!(
        watch.builds_inside.load(Ordering::SeqCst),
        0,
        "no build ran while the authority was held"
    );
}

/// The floor a bound reaches is the first version dated at or after it, over versions that
/// `insert_next_version` dated, and over a change set this host has never heard of.
#[test]
fn the_floor_a_bound_reaches_is_the_first_version_dated_at_or_after_it() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "floor");
    support::write(&path, "README.md", "one\n");
    let workspace = fixture.workspace("floor");
    let service = fixture.service();
    let clock = Arc::new(AtomicU64::new(0));
    service.inject_clock(Some(Arc::new({
        let clock = Arc::clone(&clock);
        move || TimestampMs::new(clock.load(Ordering::SeqCst))
    })));
    let mut change_set_id = None;
    for date in [100, 200, 300] {
        clock.store(date, Ordering::SeqCst);
        let record = capture_into(&fixture, workspace, change_set_id, None).expect("a version");
        change_set_id = Some(record.change_set_id);
    }
    let change_set_id = change_set_id.expect("a change set");
    let floor = |bound: u64| {
        service
            .reach_floor(change_set_id, TimestampMs::new(bound))
            .expect("the floor reads")
            .map(ChangeSetVersion::get)
    };
    assert_eq!(floor(0), Some(1));
    assert_eq!(floor(150), Some(2));
    assert_eq!(floor(300), Some(3));
    assert_eq!(
        floor(301),
        None,
        "no version is dated at or after the bound"
    );
    assert_eq!(
        service
            .reach_floor(ChangeSetId::new(kr_ipc::new_uuid()), TimestampMs::new(0))
            .expect("the floor reads"),
        None,
        "a change set that is not there reaches nothing"
    );
}
