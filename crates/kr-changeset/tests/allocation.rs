//! The allocation of a change-set version: its number, its date and its storage.
//!
//! Two captures and a derive of one change set run in every order their steps can take. Each is
//! held where it is about to take its number and its date while the others run, the clock rises or
//! steps back between the steps, a call fails after its number is taken, or the newest version is
//! deleted between two of them. After every step the dates of the retained versions never fall as
//! their numbers rise, and the counter is one above the highest number ever stored: no number is
//! taken without its version.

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
use kr_changeset::{ChangeSetError, ChangeSetService};
use kr_protocol::changeset::{
    ChangeSetVersionRecord, ExecutionReceipt, FileGrant, MaterialisationPurpose, OutputReference,
    Provenance, ToolIdentity, VersionRef,
};
use kr_protocol::ids::{ChangeSetId, ChangeSetVersion, WorkspaceId};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};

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
        admitted: None,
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
    if let Err(refusal) = service.delete_version(change_set_id, newest, None) {
        assert!(
            matches!(refusal, ChangeSetError::WrongState { .. }),
            "only a version that something holds is kept: {refusal}"
        );
    }
}

/// Runs every schedule of three calls of one change set, under one variant.
fn explore(variant: Variant) {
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

        let base = 1_000_000 + 7 * index as u64;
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
                    (false, Ok(version)) => highest = highest.max(version),
                    (true, Err(_)) => {}
                    (failing, outcome) => panic!(
                        "call {call} of schedule {schedule:?} under {variant:?}: failing {failing}, \
                         answered {outcome:?}"
                    ),
                }
                if variant == Variant::DeletingTheNewest {
                    delete_the_newest(service, change_set_id);
                }
                let rows = service.versions(change_set_id).expect("the versions read");
                for pair in rows.windows(2) {
                    assert!(
                        pair[0].captured_at_ms <= pair[1].captured_at_ms,
                        "version {} is dated {} and the version {} above it {}, after step \
                         {position} of schedule {schedule:?} under {variant:?}",
                        pair[0].version.get(),
                        pair[0].captured_at_ms.get(),
                        pair[1].version.get(),
                        pair[1].captured_at_ms.get(),
                    );
                }
                assert_eq!(
                    service.counter(change_set_id).expect("the counter reads"),
                    Some(highest + 1),
                    "the counter is one above the highest number stored, after step {position} \
                     of schedule {schedule:?} under {variant:?}"
                );
            }
        });
    }
}

/// Every order of two captures and a derive, with the clock rising between the steps.
#[test]
fn dates_follow_numbers_in_every_order_of_two_captures_and_a_derive() {
    explore(Variant::Rising);
}

/// The same orders with the clock stepping back at every step.
#[test]
fn dates_follow_numbers_when_the_clock_steps_back_at_every_step() {
    explore(Variant::SteppingBack);
}

/// The same orders with the call held first failing after its number is taken.
#[test]
fn a_call_that_fails_to_build_its_record_takes_no_number_in_any_order() {
    explore(Variant::FailingToBuild);
}

/// The same orders with the first capture refused by the store for a parent that is not there.
#[test]
fn a_capture_the_store_refuses_takes_no_number_in_any_order() {
    explore(Variant::FailingToStore);
}

/// The same orders with the newest version deleted after each call that commits.
#[test]
fn dates_follow_numbers_when_the_newest_version_is_deleted_between_calls() {
    explore(Variant::DeletingTheNewest);
}
