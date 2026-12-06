//! Workflow revisions that carry an `apply_diff` node, stored by a release that never carried the
//! kind out, are held when this release first opens their journal.
//!
//! A journal is planted as an earlier release left it (rows written with raw SQL, the version put
//! back) and opened through the service, which is where a daemon opens it. Nothing here mocks the
//! store; the runner is a recorder that says which nodes the engine asked it to carry out.

use std::sync::{Arc, Mutex};

use kr_automation::{
    ActionOutcome, ActionRunner, AutomationService, Dispatch, Host, WorkflowStore, stand_in_output,
};
use kr_protocol::automation::{
    WorkflowActionKind, WorkflowDefinition, WorkflowEnableParams, WorkflowRunParams,
    WorkflowRunStatus,
};
use kr_protocol::ids::{CausalRootId, GrantId, WorkflowId};
use kr_protocol::scalars::{Nullable, U64, Uuid};

mod common;

use common::Submit;

/// What the engine was asked to carry out, by node.
#[derive(Default)]
struct Recording {
    asked: Mutex<Vec<String>>,
}

impl ActionRunner for Recording {
    fn cancel(&self, _dispatch: &Dispatch<'_>) -> kr_automation::Cancellation {
        kr_automation::Cancellation::Unsupported
    }

    fn execute(
        &self,
        dispatch: &Dispatch<'_>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = kr_automation::Result<ActionOutcome>> + Send>,
    > {
        self.asked
            .lock()
            .expect("the record")
            .push(dispatch.node.node_id.clone());
        let output = stand_in_output(dispatch.node.action_kind);
        Box::pin(async move { Ok(ActionOutcome::Success { output }) })
    }
}

fn workflow(value: u8) -> WorkflowId {
    WorkflowId::new(Uuid::from_bytes([value; 16]))
}

fn grant() -> GrantId {
    GrantId::new(Uuid::from_bytes([0x71; 16]))
}

/// The versions a journal can be at when this release opens it and has not yet held its apply
/// nodes: 6, which is brought forward to the base first, and the base itself.
const PLANTED_VERSIONS: [u32; 2] = [6, kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION];

/// A one-node definition of `kind`.
fn definition(id: u8, revision: u64, kind: WorkflowActionKind) -> WorkflowDefinition {
    let mut document = kr_automation::create_workflow_definition(
        workflow(id),
        revision,
        "stored by an earlier release",
        grant(),
        vec![common::node(&format!("node-{id}-{revision}"), kind)],
        Vec::new(),
    );
    document.revision = U64::new(revision);
    document
}

/// An enabled revision whose apply node carries parameters no release can decode.
fn undecodable(id: u8, revision: u64) -> Planted {
    let mut stored = planted(id, revision, WorkflowActionKind::ApplyDiff, true, false);
    stored.document.nodes[0].action_params = "not parameters".to_owned();
    stored
}

/// What one planted revision is like.
struct Planted {
    document: WorkflowDefinition,
    enabled: bool,
    paused: bool,
}

fn planted(
    id: u8,
    revision: u64,
    kind: WorkflowActionKind,
    enabled: bool,
    paused: bool,
) -> Planted {
    Planted {
        document: definition(id, revision, kind),
        enabled,
        paused,
    }
}

/// Writes a journal as an earlier release left it: this build's tables, the rows given and the
/// version `version`. The tables do not differ between the versions this build reads.
fn plant(directory: &std::path::Path, version: u32, revisions: &[Planted]) {
    drop(WorkflowStore::open(directory).expect("a new journal"));
    let connection = journal_connection(directory);
    for revision in revisions {
        insert(&connection, revision);
    }
    connection
        .pragma_update(None, "user_version", version)
        .expect("the version is put back");
}

fn journal_connection(directory: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(directory.join(kr_automation::store::WORKFLOW_DB_NAME))
        .expect("the journal opens")
}

fn insert(connection: &rusqlite::Connection, revision: &Planted) {
    let document = &revision.document;
    connection
        .execute(
            "INSERT INTO workflow_definitions (
                workflow_id, revision, name, description, definition_json,
                grant_reference, enabled, paused, installed_at_ms, installed_under
            ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, 1000, NULL)",
            rusqlite::params![
                document.workflow_id.to_string(),
                i64::try_from(document.revision.get()).expect("a revision"),
                document.name,
                serde_json::to_string(document).expect("the definition's text"),
                document.grant_reference.to_string(),
                i64::from(revision.enabled),
                i64::from(revision.paused),
            ],
        )
        .expect("a row of an earlier release's");
}

fn version_of(directory: &std::path::Path) -> u32 {
    rusqlite::Connection::open(directory.join(kr_automation::store::WORKFLOW_DB_NAME))
        .expect("the journal opens")
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("the version")
}

/// The service a daemon opens: every right under the planted grant, and the recording runner.
fn open(directory: &std::path::Path, runner: Arc<Recording>) -> AutomationService {
    AutomationService::open(
        directory,
        Host {
            environment_id: common::environment(),
            runner,
            authority: common::every_right(&[grant()]),
            clock: Arc::new(kr_automation::SystemClock),
            ceilings: Arc::new(kr_automation::FixedCeilings {
                sessions: 128,
                managed_spend: 0,
            }),
        },
    )
    .expect("the journal opens")
}

/// The reasons the journal recorded for each revision's pause, newest last.
fn pauses_of(store: &WorkflowStore, id: u8, revision: u64) -> Vec<String> {
    store
        .events_after(
            0,
            &[
                kr_automation::store::ATTENTION_WORKFLOW_PAUSED,
                kr_automation::store::ATTENTION_WORKFLOW_RESUMED,
            ],
            10_000,
        )
        .expect("the events read")
        .into_iter()
        .filter_map(|event| match event.kind {
            kr_automation::store::JournalEventKind::WorkflowPaused {
                workflow_id,
                revision: paused,
                reason,
            } if workflow_id == workflow(id) && paused == revision => Some(reason),
            _ => None,
        })
        .collect()
}

fn resumed_count(store: &WorkflowStore, id: u8, revision: u64) -> usize {
    store
        .events_after(
            0,
            &[
                kr_automation::store::ATTENTION_WORKFLOW_PAUSED,
                kr_automation::store::ATTENTION_WORKFLOW_RESUMED,
            ],
            10_000,
        )
        .expect("the events read")
        .into_iter()
        .filter(|event| {
            matches!(
                &event.kind,
                kr_automation::store::JournalEventKind::WorkflowResumed {
                    workflow_id, revision: resumed, ..
                } if *workflow_id == workflow(id) && *resumed == revision
            )
        })
        .count()
}

fn paused(service: &AutomationService, id: u8, revision: u64) -> bool {
    service
        .store()
        .is_paused(workflow(id), revision)
        .expect("the pause is read")
}

fn enabled(service: &AutomationService, id: u8, revision: u64) -> bool {
    service
        .store()
        .get_definition(workflow(id), revision)
        .expect("the definition reads")
        .expect("it is stored")
        .enabled
}

async fn run(
    service: &AutomationService,
    id: u8,
    revision: u64,
    event: &str,
) -> kr_automation::Result<kr_protocol::automation::WorkflowRunResult> {
    service
        .submit_run(
            &WorkflowRunParams {
                workflow_id: workflow(id),
                revision: U64::new(revision),
                event_id: event.to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
            kr_ipc::now_ms().get(),
        )
        .await
}

/// KR-REQ-18.04: every revision that carries an `apply_diff` node and is enabled when this release
/// first opens its journal is paused, whatever version that journal was at; a revision that is
/// disabled, already paused or carries no apply node is left as it was; and the owner's enable
/// lets the node run.
#[tokio::test]
async fn every_stored_apply_revision_that_is_enabled_is_paused_when_the_journal_opens() {
    for version in PLANTED_VERSIONS {
        let directory = tempfile::tempdir().expect("a directory");
        plant(
            directory.path(),
            version,
            &[
                // Two enabled revisions of one workflow: derived triggers match any of them.
                planted(1, 1, WorkflowActionKind::ApplyDiff, true, false),
                planted(1, 2, WorkflowActionKind::ApplyDiff, true, false),
                // Already paused: stays so, with no second event.
                planted(2, 1, WorkflowActionKind::ApplyDiff, true, true),
                // Disabled and never paused: its first enable is an ordinary enable.
                planted(3, 1, WorkflowActionKind::ApplyDiff, false, false),
                // No apply node.
                planted(4, 1, WorkflowActionKind::RunTests, true, false),
                // An apply node whose parameters no longer decode is judged by its kind.
                undecodable(5, 1),
            ],
        );
        let recording = Arc::new(Recording::default());
        let service = open(directory.path(), Arc::clone(&recording));

        for (id, revision) in [(1, 1), (1, 2), (5, 1)] {
            assert!(
                paused(&service, id, revision),
                "v{version}: revision {revision} of workflow {id} is paused"
            );
            let reasons = pauses_of(service.store(), id, revision);
            assert_eq!(reasons.len(), 1, "v{version}: one fact each: {reasons:?}");
            assert!(
                reasons[0].contains("apply_diff") && reasons[0].contains(&revision.to_string()),
                "v{version}: the reason names the kind and the revision: {reasons:?}"
            );
        }
        assert!(paused(&service, 2, 1));
        assert!(
            pauses_of(service.store(), 2, 1).is_empty(),
            "v{version}: an existing pause is not recorded again"
        );
        assert!(
            !paused(&service, 3, 1),
            "v{version}: a disabled revision is untouched"
        );
        assert!(!enabled(&service, 3, 1));
        assert!(
            !paused(&service, 4, 1),
            "v{version}: a revision with no apply node is untouched"
        );
        assert_eq!(
            version_of(directory.path()),
            kr_automation::store::WORKFLOW_HOLD_SCHEMA_VERSION,
            "v{version}: the journal is raised"
        );

        // The held revision runs nothing until the owner enables it.
        let refused = run(&service, 1, 2, "evt-held")
            .await
            .expect_err("a paused revision");
        assert!(
            matches!(refused, kr_automation::AutomationError::WorkflowPaused(_)),
            "v{version}: {refused:?}"
        );
        assert!(recording.asked.lock().expect("the record").is_empty());

        service
            .submit_enable(
                &WorkflowEnableParams {
                    workflow_id: workflow(1),
                    revision: U64::new(2),
                },
                kr_ipc::now_ms().get(),
            )
            .expect("the owner enables it");
        assert!(!paused(&service, 1, 2));
        assert_eq!(resumed_count(service.store(), 1, 2), 1, "v{version}");
        let started = run(&service, 1, 2, "evt-after-the-enable")
            .await
            .expect("an enabled revision runs");
        assert_eq!(started.status, WorkflowRunStatus::Completed, "v{version}");
        assert_eq!(
            recording.asked.lock().expect("the record").as_slice(),
            ["node-1-2"],
            "v{version}: the node reaches the runner once the owner has enabled it"
        );
    }
}

/// KR-REQ-18.04: the hold is made once. A revision the owner enabled after it stays enabled
/// when the journal is opened again.
#[tokio::test]
async fn the_hold_is_made_once() {
    let directory = tempfile::tempdir().expect("a directory");
    plant(
        directory.path(),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        &[planted(1, 1, WorkflowActionKind::ApplyDiff, true, false)],
    );
    {
        let service = open(directory.path(), Arc::default());
        assert!(paused(&service, 1, 1));
        service
            .submit_enable(
                &WorkflowEnableParams {
                    workflow_id: workflow(1),
                    revision: U64::new(1),
                },
                kr_ipc::now_ms().get(),
            )
            .expect("the owner enables it");
    }
    let service = open(directory.path(), Arc::default());
    assert!(enabled(&service, 1, 1));
    assert!(
        !paused(&service, 1, 1),
        "the owner's enable is not undone by the next open"
    );
    assert_eq!(
        pauses_of(service.store(), 1, 1).len(),
        1,
        "one pause, not two"
    );
}

/// KR-REQ-18.04: a new journal starts at the base version; a journal is raised only when it holds
/// an apply node or is given one, and a revision installed after the raise is not held.
#[tokio::test]
async fn a_journal_is_raised_only_when_it_holds_or_is_given_an_apply_node() {
    let directory = tempfile::tempdir().expect("a directory");
    // Created by this release, with nothing in it.
    drop(WorkflowStore::open(directory.path()).expect("a new journal"));
    assert_eq!(
        version_of(directory.path()),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        "a new journal starts at the base"
    );
    let service = open(directory.path(), Arc::default());
    assert_eq!(
        version_of(directory.path()),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        "opening a journal that holds no apply node raises nothing"
    );

    // An apply revision installed through the service raises the journal.
    let apply = definition(1, 1, WorkflowActionKind::ApplyDiff);
    service
        .submit_install(
            &kr_protocol::automation::WorkflowInstallParams {
                workflow_id: apply.workflow_id,
                revision: apply.revision,
                definition: apply.clone(),
                grant_reference: apply.grant_reference,
            },
            kr_ipc::now_ms().get(),
        )
        .expect("the install");
    assert_eq!(
        version_of(directory.path()),
        kr_automation::store::WORKFLOW_HOLD_SCHEMA_VERSION,
        "the first apply revision raises the journal"
    );
    service
        .submit_enable(
            &WorkflowEnableParams {
                workflow_id: apply.workflow_id,
                revision: apply.revision,
            },
            kr_ipc::now_ms().get(),
        )
        .expect("the owner enables it");
    drop(service);

    let service = open(directory.path(), Arc::default());
    assert!(enabled(&service, 1, 1));
    assert!(
        !paused(&service, 1, 1),
        "a revision installed after the hold is not held"
    );
    assert!(pauses_of(service.store(), 1, 1).is_empty());
}

/// KR-REQ-18.04: an install through the service that raises the journal holds the revisions
/// already in it in the install's own transaction. When the hold cannot be made, the install
/// fails: the new revision is not stored, the version does not move, and no revision is paused.
#[tokio::test]
async fn an_install_whose_hold_fails_leaves_neither_the_revision_nor_the_version() {
    let directory = tempfile::tempdir().expect("a directory");
    // An empty journal opens at the base and stays there.
    let service = open(directory.path(), Arc::default());
    // A revision an earlier release stored arrives beside the open service, and no fact can be
    // recorded for the pause the hold would make.
    {
        let connection = journal_connection(directory.path());
        insert(
            &connection,
            &planted(1, 1, WorkflowActionKind::ApplyDiff, true, false),
        );
        connection
            .execute_batch(
                "CREATE TRIGGER no_event BEFORE INSERT ON outbox_events
                 BEGIN SELECT RAISE(ABORT, 'no event can be recorded'); END;",
            )
            .expect("the trigger");
    }

    let apply = definition(2, 1, WorkflowActionKind::ApplyDiff);
    service
        .submit_install(
            &kr_protocol::automation::WorkflowInstallParams {
                workflow_id: apply.workflow_id,
                revision: apply.revision,
                definition: apply.clone(),
                grant_reference: apply.grant_reference,
            },
            kr_ipc::now_ms().get(),
        )
        .expect_err("the hold fails, so the install does");

    assert!(
        service
            .store()
            .get_definition(workflow(2), 1)
            .expect("the definition reads")
            .is_none(),
        "the new revision is not stored"
    );
    assert_eq!(
        version_of(directory.path()),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        "the version did not move"
    );
    assert!(
        !paused(&service, 1, 1),
        "the revision that was there is not paused"
    );
}

/// The journal's attention records of `event_type`, counted.
fn attention_rows(directory: &std::path::Path, event_type: &str) -> i64 {
    journal_connection(directory)
        .query_row(
            "SELECT COUNT(*) FROM outbox_events WHERE event_type = ?1",
            [event_type],
            |row| row.get(0),
        )
        .expect("the count")
}

/// A journal at `version` whose root run finished and whose chain then ran out at a reservation,
/// opened through the service. Revision 3 is the run's workflow, a plain revision.
async fn an_exhausted_chain(
    directory: &std::path::Path,
    version: u32,
    revisions: &[Planted],
) -> (AutomationService, CausalRootId) {
    let mut planted_revisions = vec![planted(3, 1, WorkflowActionKind::RunTests, true, false)];
    planted_revisions.extend(revisions.iter().map(|revision| Planted {
        document: revision.document.clone(),
        enabled: revision.enabled,
        paused: revision.paused,
    }));
    plant(directory, version, &planted_revisions);
    let service = open(directory, Arc::default());
    let root = run(&service, 3, 1, "evt-root")
        .await
        .expect("the root runs")
        .causal_root_id;
    service
        .store()
        .reserve_budget_action(root, 0, 0, kr_ipc::now_ms().get() + 3_600_001)
        .expect_err("the chain is out of lifetime");
    (service, root)
}

/// KR-REQ-25.17: the first rearm raises the journal to version 10, and a journal whose chain ran
/// out and was never rearmed stays where it was.
///
/// A journal at 9 holds an enabled apply revision the owner has enabled. The rearm writes 10 and
/// leaves the revision as it was, and the journal opens at 10 afterwards. A journal at the base
/// whose chain ran out and has not been rearmed keeps the base: the chain's exhaustion alone
/// raises nothing.
#[tokio::test]
async fn the_first_rearm_raises_the_journal_to_ten_and_a_journal_that_never_rearmed_stays() {
    let directory = tempfile::tempdir().expect("a directory");
    let apply = planted(1, 1, WorkflowActionKind::ApplyDiff, true, false);
    let (service, root) = an_exhausted_chain(directory.path(), 9, &[apply]).await;
    assert_eq!(version_of(directory.path()), 9);
    service
        .submit_rearm(root, grant(), 0, kr_ipc::now_ms().get())
        .expect("an authorised rearm");
    assert_eq!(
        version_of(directory.path()),
        10,
        "the rearm's record that ends the item raises the journal"
    );
    assert!(enabled(&service, 1, 1));
    assert!(
        !paused(&service, 1, 1),
        "the revision is as the owner left it"
    );
    drop(service);
    let service = open(directory.path(), Arc::default());
    assert_eq!(version_of(directory.path()), 10, "the journal opens at 10");
    assert!(enabled(&service, 1, 1));
    assert!(!paused(&service, 1, 1));

    // The chain ran out and nobody rearmed it.
    let never = tempfile::tempdir().expect("a directory");
    let (service, root) = an_exhausted_chain(never.path(), 8, &[]).await;
    let budget = service.store().get_budget(root).unwrap().unwrap();
    assert!(budget.exhausted, "the chain ran out");
    assert_eq!(budget.generation, 0);
    assert_eq!(
        version_of(never.path()),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        "a chain that ran out raises nothing until it is rearmed"
    );
}

/// KR-REQ-18.04: a journal at 9 that holds an enabled apply revision is opened and nothing moves.
///
/// Version 9 says the hold was made, so this release does not make it again, whatever version this
/// release writes later.
#[tokio::test]
async fn a_journal_at_nine_with_an_enabled_apply_revision_is_opened_and_nothing_moves() {
    let directory = tempfile::tempdir().expect("a directory");
    plant(
        directory.path(),
        9,
        &[planted(1, 1, WorkflowActionKind::ApplyDiff, true, false)],
    );
    let service = open(directory.path(), Arc::default());
    assert!(enabled(&service, 1, 1));
    assert!(!paused(&service, 1, 1), "the hold is not made twice");
    assert_eq!(version_of(directory.path()), 9);
    assert!(pauses_of(service.store(), 1, 1).is_empty());
}

/// KR-REQ-18.04: a rearm at version 8 holds a revision an earlier release stored and writes 10,
/// in one transaction.
///
/// An earlier release's enabled apply revision arrives beside the open service. The rearm pauses
/// it, records the pause and writes the version together with the record that ends the item. When
/// the pause cannot be recorded, the rearm fails whole: the revision is not paused, the version is
/// not written, the chain is exhausted at its old generation and no record ends its item.
#[tokio::test]
async fn a_rearm_at_eight_holds_a_revision_an_earlier_release_stored_and_writes_ten_together() {
    let base = kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION;
    let arrives = |directory: &std::path::Path| {
        insert(
            &journal_connection(directory),
            &planted(1, 1, WorkflowActionKind::ApplyDiff, true, false),
        );
    };

    let directory = tempfile::tempdir().expect("a directory");
    let (service, root) = an_exhausted_chain(directory.path(), base, &[]).await;
    arrives(directory.path());
    assert!(!paused(&service, 1, 1));
    service
        .submit_rearm(root, grant(), 0, kr_ipc::now_ms().get())
        .expect("an authorised rearm");
    assert!(paused(&service, 1, 1), "the rearm held the revision");
    assert_eq!(pauses_of(service.store(), 1, 1).len(), 1);
    assert_eq!(version_of(directory.path()), 10);
    assert_eq!(
        attention_rows(directory.path(), "attention.causal_rearmed"),
        1
    );

    // The pause cannot be recorded, and nothing else the rearm wrote is kept.
    let failing = tempfile::tempdir().expect("a directory");
    let (service, root) = an_exhausted_chain(failing.path(), base, &[]).await;
    arrives(failing.path());
    journal_connection(failing.path())
        .execute_batch(
            "CREATE TRIGGER no_pause BEFORE INSERT ON outbox_events
             WHEN NEW.event_type = 'attention.workflow_paused'
             BEGIN SELECT RAISE(ABORT, 'no pause can be recorded'); END;",
        )
        .expect("the trigger");
    service
        .submit_rearm(root, grant(), 0, kr_ipc::now_ms().get())
        .expect_err("the hold fails, so the rearm does");
    assert!(!paused(&service, 1, 1), "the revision is not paused");
    assert_eq!(version_of(failing.path()), base, "the version did not move");
    let budget = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!((budget.generation, budget.exhausted), (0, true));
    assert_eq!(
        attention_rows(failing.path(), "attention.causal_rearmed"),
        0
    );
}

/// KR-REQ-18.04: the first apply revision stored after a rearm at version 8 arrives disabled and
/// unpaused, with no pause recorded for it.
///
/// A revision that is stored starts disabled, and the hold pauses an enabled one, so the rearm's
/// own hold has nothing to do for it.
#[tokio::test]
async fn the_first_apply_revision_stored_after_a_rearm_is_not_held() {
    let directory = tempfile::tempdir().expect("a directory");
    let (service, root) = an_exhausted_chain(
        directory.path(),
        kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION,
        &[],
    )
    .await;
    service
        .submit_rearm(root, grant(), 0, kr_ipc::now_ms().get())
        .expect("an authorised rearm");
    assert_eq!(
        service
            .store()
            .get_budget(root)
            .unwrap()
            .unwrap()
            .generation,
        1,
        "the rearm ran"
    );

    let apply = definition(1, 1, WorkflowActionKind::ApplyDiff);
    service
        .submit_install(
            &kr_protocol::automation::WorkflowInstallParams {
                workflow_id: apply.workflow_id,
                revision: apply.revision,
                definition: apply.clone(),
                grant_reference: apply.grant_reference,
            },
            kr_ipc::now_ms().get(),
        )
        .expect("the install");
    assert!(
        !enabled(&service, 1, 1),
        "a stored revision starts disabled"
    );
    assert!(!paused(&service, 1, 1));
    assert!(pauses_of(service.store(), 1, 1).is_empty());
}
