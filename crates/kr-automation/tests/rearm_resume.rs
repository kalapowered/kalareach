//! A rearm resumes the runs a chain's ceilings paused at a node reservation.
//!
//! A node that meets a causal ceiling pauses its run, and the budget the rearm gives the chain
//! does not move that run on. These cases hold what the rearm owes the paused runs of its chain:
//! the run goes on from the node that was refused, nodes that ran do not run again, and a run
//! that a fresh budget could not carry is left as it is.
//!
//! Every chain is built the way a host builds one: a root started through `workflow.run`, and a
//! descendant that the host's own trigger dispatcher admits from the root's event.

use std::sync::{Arc, Mutex};

use kr_automation::{
    ActionOutcome, ActionRunner, AutomationService, Cancellation, CausalBudget, Dispatch,
    ManualClock, create_workflow_definition,
};
use kr_protocol::automation::{
    EdgeCondition, NodeStatus, WorkflowActionKind, WorkflowDefinition, WorkflowEdge,
    WorkflowEnableParams, WorkflowInstallParams, WorkflowPauseParams, WorkflowRunParams,
    WorkflowRunStatus,
};
use kr_protocol::ids::{CausalRootId, GrantId, WorkflowId, WorkflowRunId};
use kr_protocol::scalars::{Nullable, Uuid};

mod common;

use common::Submit;

fn workflow_id(v: u8) -> WorkflowId {
    WorkflowId::new(Uuid::from_bytes([v; 16]))
}

fn grant_id(v: u8) -> GrantId {
    GrantId::new(Uuid::from_bytes([v; 16]))
}

/// Grant 1 carries every right, which the definitions here name and a rearm is asked under.
fn authority() -> Arc<kr_automation::GrantTable> {
    common::every_right(&[grant_id(1)])
}

/// A runner that records the node of each dispatch it is asked for.
#[derive(Default)]
struct Counting {
    calls: Mutex<Vec<String>>,
}

impl Counting {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("the record").clone()
    }
}

impl ActionRunner for Counting {
    fn cancel(&self, _dispatch: &Dispatch<'_>) -> Cancellation {
        Cancellation::Unsupported
    }

    fn execute(
        &self,
        dispatch: &Dispatch<'_>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = kr_automation::Result<ActionOutcome>> + Send>,
    > {
        let kind = dispatch.node.action_kind;
        self.calls
            .lock()
            .expect("the record")
            .push(dispatch.node.node_id.clone());
        Box::pin(async move {
            Ok(ActionOutcome::Success {
                output: kr_automation::stand_in_output(kind),
            })
        })
    }
}

fn definition(
    id: u8,
    name: &str,
    trigger: &str,
    nodes: &[(&str, WorkflowActionKind)],
) -> WorkflowDefinition {
    let edges = nodes
        .windows(2)
        .map(|pair| WorkflowEdge {
            from_node: pair[0].0.to_owned(),
            to_node: pair[1].0.to_owned(),
            condition: EdgeCondition::Success,
        })
        .collect();
    let mut def = create_workflow_definition(
        workflow_id(id),
        1,
        name,
        grant_id(1),
        nodes
            .iter()
            .map(|(node_id, kind)| common::node(node_id, *kind))
            .collect(),
        edges,
    );
    def.trigger.event_type = trigger.to_owned();
    def
}

fn install_and_enable(service: &AutomationService, def: &WorkflowDefinition, now_ms: u64) {
    service
        .submit_install(
            &WorkflowInstallParams {
                workflow_id: def.workflow_id,
                revision: def.revision,
                definition: def.clone(),
                grant_reference: def.grant_reference,
            },
            now_ms,
        )
        .expect("the definition installs");
    service
        .submit_enable(
            &WorkflowEnableParams {
                workflow_id: def.workflow_id,
                revision: def.revision,
            },
            now_ms,
        )
        .expect("the revision enables");
}

fn run_params(def: &WorkflowDefinition, event_id: &str) -> WorkflowRunParams {
    WorkflowRunParams {
        workflow_id: def.workflow_id,
        revision: def.revision,
        event_id: event_id.to_owned(),
        event_type: "manual".to_owned(),
        event_payload: Nullable::null(),
    }
}

fn host(sessions: u64, runner: &Arc<Counting>, clock: &Arc<ManualClock>) -> kr_automation::Host {
    kr_automation::Host {
        environment_id: common::environment(),
        runner: Arc::clone(runner) as Arc<dyn ActionRunner>,
        authority: authority(),
        clock: Arc::clone(clock) as Arc<dyn kr_automation::HostClock>,
        ceilings: Arc::new(kr_automation::FixedCeilings {
            sessions,
            managed_spend: 0,
        }),
    }
}

/// A pause planted on the node at an index, with the text its refusal leaves for the chain's root.
type Plant = (usize, fn(CausalRootId) -> String);

/// What a chain is made of: the sessions its host admits, the nodes of the run that pauses, the
/// actions that remain for that run, whether a refused descendant is kept for the rearm, whether
/// a second workflow of the same shape runs after the first in the same chain, the time the
/// clock reads when the first run starts, and the pauses planted on the first run's nodes (by
/// index, with the text each leaves) in place of running it.
struct Plan {
    sessions: u64,
    nodes: &'static [(&'static str, WorkflowActionKind)],
    actions_left: Option<u64>,
    continuation: bool,
    second: bool,
    late_ms: Option<u64>,
    pause_target: bool,
    plant: Vec<Plant>,
}

/// Two plain nodes, an allowance for the first only, and nothing else.
fn two_notices() -> Plan {
    Plan {
        sessions: 128,
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        actions_left: Some(1),
        continuation: false,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    }
}

/// A chain whose descendant run paused at a node reservation.
struct Chain {
    service: Arc<AutomationService>,
    runner: Arc<Counting>,
    clock: Arc<ManualClock>,
    journal: tempfile::TempDir,
    root: CausalRootId,
    run_id: WorkflowRunId,
    second_run_id: Option<WorkflowRunId>,
    target: WorkflowDefinition,
}

/// Builds the chain of `plan`: a root run, the descendant `target` that the root's event admits,
/// the allowance planted for it, and its execution up to the pause.
async fn paused_chain(plan: &Plan) -> Chain {
    let runner = Arc::new(Counting::default());
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = Arc::new(
        AutomationService::open(journal.path(), host(plan.sessions, &runner, &clock))
            .expect("the journal opens"),
    );
    let root_def = definition(
        20,
        "root",
        "manual",
        &[("r", WorkflowActionKind::CaptureChangeset)],
    );
    let target = definition(21, "target", "changeset.captured", plan.nodes);
    install_and_enable(&service, &root_def, 1_000);
    install_and_enable(&service, &target, 1_000);
    if plan.second {
        let sibling = definition(23, "sibling", "changeset.captured", plan.nodes);
        install_and_enable(&service, &sibling, 1_000);
    }
    if plan.continuation {
        let refused = definition(
            22,
            "refused",
            "changeset.materialized",
            &[("c", WorkflowActionKind::AttentionNotice)],
        );
        install_and_enable(&service, &refused, 1_000);
    }
    let root = service
        .submit_run(&run_params(&root_def, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    let admitted = service.admit_triggers(1_100);
    assert!(admitted.stopped.is_none(), "{:?}", admitted.stopped);
    assert_eq!(
        admitted.started.len(),
        1 + usize::from(plan.second),
        "{:?}",
        admitted.decisions
    );
    // The target runs first, then its sibling, whatever order the pass returned them in.
    let mut handles = admitted.started;
    handles.sort_by_key(|started| {
        let record = service
            .store()
            .get_run_record(started.run_id())
            .unwrap()
            .expect("recorded");
        record.workflow_id != target.workflow_id
    });
    let run_id = handles[0].run_id();
    let second_run_id = handles.get(1).map(kr_automation::StartedRun::run_id);
    if !plan.plant.is_empty() {
        // The run is paused as a refusal at a reservation leaves it, without its nodes having
        // run, and the chain is out of budget.
        let first = handles.remove(0);
        for (index, reason) in &plan.plant {
            service
                .store()
                .pause_on_refusal(run_id, plan.nodes[*index].0, &reason(root), 1_150)
                .expect("the pause is recorded");
        }
        drop(first);
        let mut budget = service.store().get_budget(root).unwrap().unwrap();
        budget.exhaust();
        service.store().save_budget(&budget).unwrap();
    }
    if plan.pause_target {
        // The workflow is paused after the run was admitted and before its first node runs.
        service
            .submit_pause(
                &WorkflowPauseParams {
                    workflow_id: target.workflow_id,
                    revision: target.revision,
                    reason: Nullable::null(),
                },
                1_150,
            )
            .expect("the workflow pauses");
    }
    if plan.actions_left.is_some() || plan.late_ms.is_some() {
        let mut budget = service.store().get_budget(root).unwrap().unwrap();
        if let Some(left) = plan.actions_left {
            budget.total_actions = budget.max_actions - left;
        }
        service.store().save_budget(&budget).unwrap();
        if let Some(late) = plan.late_ms {
            // The chain's lifetime is short and the clock is past it when the run starts. The
            // store's save does not write a ceiling, so the journal connection sets it.
            rusqlite::Connection::open(journal.path().join(kr_automation::store::WORKFLOW_DB_NAME))
                .expect("the journal opens")
                .execute(
                    "UPDATE causal_budgets SET max_lifetime_ms = 5000 WHERE causal_root_id = ?1",
                    rusqlite::params![root.to_string()],
                )
                .expect("the lifetime ceiling is set");
            clock.set(late);
        }
    }
    for started in handles {
        let _ = service.execute(started).await;
    }
    if plan.continuation {
        // The success event of the target's first node triggers the workflow the exhausted
        // chain refuses, which the chain keeps for the rearm.
        let decisions = service.admit_triggers(1_200).decisions;
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        decisions[0]
            .outcome
            .as_ref()
            .expect_err("the chain refuses it");
    }
    Chain {
        service,
        runner,
        clock,
        journal,
        root,
        run_id,
        second_run_id,
        target,
    }
}

impl Chain {
    fn connection(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(
            self.journal
                .path()
                .join(kr_automation::store::WORKFLOW_DB_NAME),
        )
        .expect("the journal opens")
    }

    fn status(&self, run_id: WorkflowRunId) -> WorkflowRunStatus {
        self.service
            .store()
            .run_status(run_id)
            .unwrap()
            .expect("the run is recorded")
    }

    fn generation(&self, run_id: WorkflowRunId) -> u64 {
        self.service
            .store()
            .get_run_record(run_id)
            .unwrap()
            .expect("the run is recorded")
            .generation
    }

    fn node(&self, run_id: WorkflowRunId, node_id: &str) -> NodeStatus {
        self.service
            .store()
            .node_status(run_id, node_id)
            .unwrap()
            .expect("the node is recorded")
    }

    /// The text a node's refusal or failure left in its receipt.
    fn node_error(&self, run_id: WorkflowRunId, node_id: &str) -> Option<String> {
        self.connection()
            .query_row(
                "SELECT error_json FROM node_receipts WHERE run_id = ?1 AND node_id = ?2",
                rusqlite::params![run_id.to_string(), node_id],
                |row| row.get(0),
            )
            .expect("the receipt is recorded")
    }

    fn rows(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .expect("a count")
    }

    /// The outbox position the next event will take after.
    fn position(&self) -> i64 {
        self.rows("SELECT COALESCE(MAX(outbox_id), 0) FROM outbox_events")
    }

    /// How many events written after `position` have `run_id` as their own run.
    fn events_of_run_after(&self, position: i64, run_id: WorkflowRunId) -> i64 {
        self.connection()
            .query_row(
                "SELECT COUNT(*) FROM outbox_events WHERE outbox_id > ?1 \
                 AND payload_json LIKE ?2",
                rusqlite::params![position, format!("%\"run_id\":\"{run_id}\"%")],
                |row| row.get(0),
            )
            .expect("a count")
    }

    fn causal_limit_rows(&self) -> i64 {
        self.rows("SELECT COUNT(*) FROM outbox_events WHERE event_type = 'attention.causal_limit'")
    }

    fn kept_continuations(&self) -> i64 {
        self.rows("SELECT COUNT(*) FROM chain_continuations")
    }

    fn rearm(&self, now_ms: u64) -> kr_automation::Rearmed {
        self.rearm_leaving(0, now_ms)
    }

    /// A rearm of the chain that stands on generation `leaves`.
    fn rearm_leaving(&self, leaves: u64, now_ms: u64) -> kr_automation::Rearmed {
        self.service
            .submit_rearm(self.root, grant_id(1), leaves, now_ms)
            .expect("an authorised rearm")
    }

    /// Runs the chain's budget out, as a breached ceiling does.
    fn run_out(&self) {
        let mut budget = self.service.store().get_budget(self.root).unwrap().unwrap();
        budget.exhaust();
        self.service.store().save_budget(&budget).unwrap();
    }

    /// Starts every queued run, as the dispatcher does until it finds none, and keeps each handle.
    fn start_all(&self, now_ms: u64) -> Vec<kr_automation::StartedRun> {
        let mut handles = Vec::new();
        loop {
            let pass = self.service.start_queued(now_ms);
            assert!(pass.stopped.is_none(), "{:?}", pass.stopped);
            if pass.started.is_empty() {
                return handles;
            }
            handles.extend(pass.started);
        }
    }
}

/// KR-REQ-25.17: a rearm resumes a run that a ceiling paused at an action reservation, and the
/// run goes on from the node that was refused.
///
/// The run has two nodes and an allowance for one. The second is refused and the run pauses.
/// After the rearm the same run identifier starts again, its first node's receipt and output are
/// the ones it already had, the runner is asked for no second dispatch of that node, and the run
/// completes in the chain's new generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_resumes_a_run_paused_at_an_action_reservation() {
    let chain = paused_chain(&Plan {
        sessions: 128,
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        actions_left: Some(1),
        continuation: false,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.node(run, "a"), NodeStatus::Success);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "b")
            .expect("the refusal is recorded")
            .contains("causal limit exhausted"),
    );
    assert!(
        chain
            .service
            .store()
            .get_budget(chain.root)
            .unwrap()
            .unwrap()
            .exhausted
    );
    assert_eq!(chain.runner.calls(), ["r", "a"]);
    let first_before = chain
        .service
        .store()
        .list_node_receipts(run)
        .unwrap()
        .into_iter()
        .find(|receipt| receipt.node_id == "a")
        .expect("the first node's receipt");

    chain.rearm(1_300);

    // The run waits for a slot in the new generation, with its refused node back to pending.
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
    assert_eq!(chain.node(run, "b"), NodeStatus::Pending);
    assert_eq!(chain.node_error(run, "b"), None);

    let mut started = chain.start_all(1_400);
    assert_eq!(started.len(), 1);
    let started = started.remove(0);
    assert_eq!(started.run_id(), run, "the same run goes on");
    let ran = chain
        .service
        .execute(started)
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(
        chain.runner.calls(),
        ["r", "a", "b"],
        "the first node was not dispatched a second time"
    );
    let first_after = chain
        .service
        .store()
        .list_node_receipts(run)
        .unwrap()
        .into_iter()
        .find(|receipt| receipt.node_id == "a")
        .expect("the first node's receipt");
    assert_eq!(first_after.action_id, first_before.action_id);
    assert_eq!(first_after.output, first_before.output);
    assert_eq!(chain.generation(run), 1);
    let budget = chain
        .service
        .store()
        .get_budget(chain.root)
        .unwrap()
        .unwrap();
    assert_eq!(budget.generation, 1);
    assert!(!budget.exhausted);
}

/// KR-REQ-25.17: the repeat of a rearm resumes nothing twice.
///
/// The first rearm resumes the one paused run. The same request sent again is answered from where
/// the chain is: it starts nothing and changes no run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_repeat_of_a_rearm_resumes_nothing_twice() {
    let chain = paused_chain(&Plan {
        sessions: 128,
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        actions_left: Some(1),
        continuation: false,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    chain.rearm(1_300);
    assert_eq!(
        chain.status(run),
        WorkflowRunStatus::Pending,
        "the first rearm resumed the run"
    );
    let mut started = chain.start_all(1_400);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");

    let position = chain.position();
    let repeat = chain.rearm(1_500);
    assert!(repeat.started.is_empty());
    assert!(
        chain.start_all(1_600).is_empty(),
        "nothing was resumed again"
    );
    assert_eq!(chain.status(run), WorkflowRunStatus::Completed);
    assert_eq!(chain.position(), position, "the repeat wrote nothing");
    assert_eq!(chain.runner.calls(), ["r", "a", "b"]);
}

/// KR-REQ-25.17: a resumed run gets a fresh deadline.
///
/// The rearm comes after the run's old deadline. The run starts with a new one, completes, and no
/// revision is paused for a deadline the run never had the time to meet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_run_gets_a_fresh_deadline() {
    let chain = paused_chain(&Plan {
        sessions: 128,
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        actions_left: Some(1),
        continuation: false,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    let old_deadline: i64 = chain
        .connection()
        .query_row(
            "SELECT deadline_ms FROM workflow_runs WHERE run_id = ?1",
            rusqlite::params![run.to_string()],
            |row| row.get(0),
        )
        .expect("the run's deadline");
    let late = u64::try_from(old_deadline).expect("a deadline") + 10_000;
    chain.clock.set(late);
    chain.rearm(late);

    let mut started = chain.start_all(late);
    assert_eq!(started.len(), 1, "the resumed run starts");
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert!(
        !chain
            .service
            .store()
            .is_paused(chain.target.workflow_id, chain.target.revision.get())
            .unwrap(),
        "no revision paused for the old deadline"
    );
}

/// KR-REQ-25.17: a rearm whose resumed runs were not started before a restart continues after it.
///
/// A resumed run is Pending in the journal, so the reopened service starts it from its queue; it
/// is not a running row that recovery takes up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_whose_resumed_runs_were_not_started_before_a_restart_continues_after_it() {
    let chain = paused_chain(&Plan {
        sessions: 128,
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        actions_left: Some(1),
        continuation: false,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    chain.rearm(1_300);
    assert_eq!(
        chain.status(run),
        WorkflowRunStatus::Pending,
        "the rearm resumed the run"
    );
    let Chain {
        service,
        runner,
        clock,
        journal,
        ..
    } = chain;
    drop(service);
    let reopened = AutomationService::open(journal.path(), host(128, &runner, &clock))
        .expect("the journal reopens");
    let pass = reopened.start_queued(1_400);
    assert!(pass.stopped.is_none(), "{:?}", pass.stopped);
    let mut started = pass.started;
    assert_eq!(started.len(), 1);
    let started = started.remove(0);
    assert_eq!(started.run_id(), run);
    let ran = reopened.execute(started).await.expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(runner.calls(), ["r", "a", "b"]);
}

/// Asserts what a rearm leaves of a run it must not resume: the run, its nodes and their texts are
/// as before, the chain's continuation ran on the new budget and nothing exhausted it again.
async fn assert_left_alone(chain: &Chain, paused: &[(&str, &str)]) {
    let run = chain.run_id;
    let before: Vec<Option<String>> = paused
        .iter()
        .map(|(node_id, _)| chain.node_error(run, node_id))
        .collect();
    assert_eq!(chain.kept_continuations(), 1, "one continuation is kept");
    assert!(
        chain
            .service
            .store()
            .get_budget(chain.root)
            .unwrap()
            .unwrap()
            .exhausted
    );
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    let limits = chain.causal_limit_rows();
    assert_eq!(limits, 1, "the chain was exhausted once");
    let position = chain.position();

    // The rearm admits the continuation and a free slot starts it at once; the case keeps the
    // handle, executes every run `start_queued` returns, and only then the continuation.
    let mut rearmed = chain.rearm(1_300);
    let continuation = rearmed.started.remove(0);
    let continuation_id = continuation.run_id();
    for handle in chain.start_all(1_400) {
        let _ = chain.service.execute(handle).await;
    }
    let ran = chain
        .service
        .execute(continuation)
        .await
        .expect("the continuation runs");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");

    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0, "the run keeps its old generation");
    for ((node_id, status), text) in paused.iter().zip(before) {
        let expected = if *status == "paused" {
            NodeStatus::Paused
        } else {
            NodeStatus::Pending
        };
        assert_eq!(chain.node(run, node_id), expected, "{node_id}");
        assert_eq!(chain.node_error(run, node_id), text, "{node_id}");
    }
    assert_eq!(chain.events_of_run_after(position, run), 0);
    assert_eq!(chain.generation(continuation_id), 1, "the new generation");
    let budget = chain
        .service
        .store()
        .get_budget(chain.root)
        .unwrap()
        .unwrap();
    assert!(!budget.exhausted, "the new budget was not spent again");
    assert_eq!(chain.causal_limit_rows(), limits, "no second limit row");
}

/// KR-REQ-25.17: a run that holds a session node in a chain whose host admits no session stays
/// paused, and the rest of the rearm completes.
///
/// A fresh budget cannot give such a run a session. Resuming it would meet the session node,
/// exhaust the chain a second time and refuse the continuation the rearm runs. The run is left
/// as it was, and the continuation runs on the new budget. It passes before the rearm resumes
/// anything, so it is a control: its evidence is that the skip is what keeps the run back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_the_new_budget_can_never_carry_stays_paused_and_the_rest_of_the_rearm_completes() {
    let chain = paused_chain(&Plan {
        sessions: 0,
        nodes: &[
            ("m", WorkflowActionKind::MaterializeChangeset),
            ("s", WorkflowActionKind::RunTests),
        ],
        actions_left: None,
        continuation: true,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "m"), NodeStatus::Success);
    assert_eq!(chain.node(run, "s"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "s")
            .expect("the refusal is recorded")
            .contains("created sessions"),
        "the refusal is the session ceiling's"
    );
    assert!(
        chain
            .service
            .store()
            .get_definition(chain.target.workflow_id, chain.target.revision.get())
            .unwrap()
            .expect("the definition")
            .definition
            .nodes
            .iter()
            .any(|node| kr_automation::definition::creates_session(node.action_kind)),
        "the definition holds the node that creates a session"
    );
    assert_left_alone(&chain, &[("s", "paused")]).await;
}

/// KR-REQ-25.17: the general form of the skip: a session node that comes after the paused one.
///
/// The run holds a node that an action ceiling paused, and a session node still to come, in a
/// chain whose host admits no session. Resuming the paused node would reach the session node and
/// exhaust the chain again. The run stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_with_a_later_session_node_in_a_chain_that_admits_no_session_stays_paused() {
    let chain = paused_chain(&Plan {
        sessions: 0,
        nodes: &[
            ("m", WorkflowActionKind::MaterializeChangeset),
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::RunTests),
        ],
        actions_left: Some(1),
        continuation: true,
        second: false,
        late_ms: None,
        pause_target: false,
        plant: Vec::new(),
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "a")
            .expect("the refusal is recorded")
            .contains("causal limit exhausted"),
    );
    assert_eq!(chain.node(run, "b"), NodeStatus::Pending);
    assert_left_alone(&chain, &[("a", "paused"), ("b", "pending")]).await;
}

/// KR-REQ-25.17: a run that the chain's lifetime paused is resumed.
///
/// The chain's lifetime is short and the clock is past it when the run starts, so its first node
/// is refused for the elapsed lifetime. The rearm restarts the lifetime and the run goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_paused_at_the_lifetime_reservation_is_resumed() {
    let mut plan = two_notices();
    plan.actions_left = None;
    plan.late_ms = Some(7_000);
    let chain = paused_chain(&plan).await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "a")
            .expect("the refusal is recorded")
            .contains("elapsed lifetime"),
        "the refusal is the lifetime's"
    );

    chain.rearm(7_100);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    let mut started = chain.start_all(7_200);
    assert_eq!(started.len(), 1);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(chain.runner.calls(), ["r", "a", "b"]);
}

/// KR-REQ-25.17: a run that a sibling's exhaustion paused is resumed.
///
/// The first run of the chain meets the allowance and exhausts the chain. The sibling run, which
/// came after it, is refused at its first node because the chain is already exhausted. Both are
/// resumed by the rearm, each from the node that was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_paused_because_a_sibling_exhausted_the_chain_is_resumed() {
    let mut plan = two_notices();
    plan.second = true;
    let chain = paused_chain(&plan).await;
    let first = chain.run_id;
    let sibling = chain.second_run_id.expect("the sibling run");
    assert_eq!(chain.node(first, "b"), NodeStatus::Paused);
    assert_eq!(chain.node(sibling, "a"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(sibling, "a")
            .expect("the refusal is recorded")
            .contains("already paused or exhausted"),
        "the sibling met a chain that was already exhausted"
    );

    chain.rearm(1_300);
    assert_eq!(chain.status(first), WorkflowRunStatus::Pending);
    assert_eq!(chain.status(sibling), WorkflowRunStatus::Pending);
    let started = chain.start_all(1_400);
    assert_eq!(started.len(), 2);
    for handle in started {
        let ran = chain.service.execute(handle).await.expect("a run goes on");
        assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    }
    let calls = chain.runner.calls();
    assert_eq!(calls.iter().filter(|node| *node == "a").count(), 2);
    assert_eq!(calls.iter().filter(|node| *node == "b").count(), 2);
}

/// KR-REQ-25.17: a cancelled run is not resumed by a rearm.
///
/// Two runs of the chain are paused. One is cancelled, which ends it for good. The rearm resumes
/// the other and leaves the cancelled run as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_run_is_not_resumed_by_a_rearm() {
    let mut plan = two_notices();
    plan.second = true;
    let chain = paused_chain(&plan).await;
    let first = chain.run_id;
    let sibling = chain.second_run_id.expect("the sibling run");
    chain
        .service
        .store()
        .cancel_run(sibling, "cancelled before the rearm", 1_250)
        .expect("the run is cancelled");
    assert_eq!(chain.status(sibling), WorkflowRunStatus::Cancelled);

    chain.rearm(1_300);
    assert_eq!(
        chain.status(first),
        WorkflowRunStatus::Pending,
        "the paused run is resumed"
    );
    assert_eq!(chain.status(sibling), WorkflowRunStatus::Cancelled);
    let started = chain.start_all(1_400);
    assert_eq!(started.len(), 1, "the cancelled run starts nothing");
    assert_eq!(started[0].run_id(), first);
}

/// KR-REQ-25.17: a pending run waiting for a slot is moved to the chain's new generation.
///
/// The first rearm resumes the paused run to pending, and the chain runs out again before the run
/// starts. The second rearm moves the pending run to the generation it leaves, so the run that
/// starts after it reserves in the new budget and completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_run_waiting_for_a_slot_is_moved_to_the_new_generation() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    chain.rearm(1_300);
    assert_eq!(
        chain.status(run),
        WorkflowRunStatus::Pending,
        "the first rearm resumed the run, which has not started"
    );
    assert_eq!(chain.generation(run), 1);
    chain.run_out();

    chain.rearm_leaving(1, 1_400);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(
        chain.generation(run),
        2,
        "the pending run moved with the chain"
    );
    let mut started = chain.start_all(1_500);
    assert_eq!(started.len(), 1);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    let budget = chain
        .service
        .store()
        .get_budget(chain.root)
        .unwrap()
        .unwrap();
    assert_eq!(budget.generation, 2);
    assert!(
        !budget.exhausted,
        "its reservation was met by the new budget"
    );
}

/// KR-REQ-25.17: a rearm does not resume a run that was paused for another reason.
///
/// The workflow was paused after the run was admitted, so the run paused at its first node for
/// that and not for a ceiling. The chain runs out for its own reasons and is rearmed. The run is
/// as it was: nothing resumes a run whose pause no budget can lift, and it writes no event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_does_not_resume_a_run_paused_for_another_reason() {
    let mut plan = two_notices();
    plan.actions_left = None;
    plan.pause_target = true;
    let chain = paused_chain(&plan).await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    let text = chain.node_error(run, "a").expect("the pause is recorded");
    assert!(!text.contains("causal limit exhausted"), "{text}");
    chain.run_out();

    let position = chain.position();
    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    assert_eq!(chain.node_error(run, "a"), Some(text));
    assert_eq!(chain.events_of_run_after(position, run), 0);
    assert!(chain.start_all(1_400).is_empty());
}

/// What a refusal of the chain's managed spend leaves in a node's receipt, from the budget's own
/// text. The engine cannot reach this reason, because no node kind spends managed allowance, so
/// the case takes the text from a reservation made directly against a budget.
fn spend_refusal(root: CausalRootId) -> String {
    let mut budget = CausalBudget::new(root, 0, kr_automation::Inherited::DEFAULTS);
    budget.max_managed_spend = 0;
    budget
        .reserve_action(1, 1_000)
        .expect_err("a spend the chain does not allow")
        .to_string()
}

fn review_pause(_root: CausalRootId) -> String {
    "the review node waits for a predecessor that did not settle".to_owned()
}

/// KR-REQ-25.17: a run paused for the chain's managed spend is resumed.
///
/// The refusal text is the budget's own for that reason, and the selection recognises it by its
/// text and its own root.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_paused_for_the_managed_spend_is_resumed() {
    let mut plan = two_notices();
    plan.actions_left = None;
    plan.plant = vec![(0, spend_refusal)];
    let chain = paused_chain(&plan).await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    let text = chain.node_error(run, "a").expect("the refusal is recorded");
    assert!(text.contains("managed spend"), "{text}");
    assert!(text.contains(&chain.root.to_string()), "{text}");

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
}

/// KR-REQ-25.17: a run with a review node and a ceiling node is skipped whole.
///
/// One of the run's nodes is paused for a reason no budget lifts and the other for a ceiling. The
/// run is left as it was: resuming it would only pause it again at the review. Every status, text
/// and generation is the same after the rearm, and no event names the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_with_a_review_node_and_a_ceiling_node_is_skipped_whole() {
    let mut plan = two_notices();
    plan.actions_left = None;
    plan.plant = vec![(0, review_pause), (1, spend_refusal)];
    let chain = paused_chain(&plan).await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    let review = chain.node_error(run, "a").expect("the review pause");
    let ceiling = chain.node_error(run, "b").expect("the ceiling pause");
    assert!(ceiling.contains("causal limit exhausted"), "{ceiling}");
    assert!(!review.contains("causal limit exhausted"), "{review}");

    let position = chain.position();
    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert_eq!(chain.node_error(run, "a"), Some(review));
    assert_eq!(chain.node_error(run, "b"), Some(ceiling));
    assert_eq!(chain.events_of_run_after(position, run), 0);
    assert!(chain.start_all(1_400).is_empty());
}

/// KR-REQ-25.17: a definition that cannot be read ends the rearm, and a repeat goes on.
///
/// The host admits no session, so the rearm reads the definition of a run it considers resuming.
/// The document of that run's workflow is made unreadable. The rearm ends with the read's error
/// and changes nothing: the budget, the run, its nodes, the version and the event stream are as
/// they were. With the document restored the rearm goes on and leaves the run, which holds a node
/// that creates a session, as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_definition_that_cannot_be_read_ends_the_rearm_and_a_repeat_goes_on() {
    let mut plan = two_notices();
    plan.sessions = 0;
    plan.nodes = &[
        ("a", WorkflowActionKind::AttentionNotice),
        ("b", WorkflowActionKind::RunTests),
    ];
    plan.actions_left = None;
    plan.plant = vec![(0, spend_refusal)];
    let chain = paused_chain(&plan).await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert!(
        chain
            .service
            .store()
            .get_budget(chain.root)
            .unwrap()
            .unwrap()
            .exhausted
    );
    let workflow = chain.target.workflow_id.to_string();
    let document: String = chain
        .connection()
        .query_row(
            "SELECT definition_json FROM workflow_definitions WHERE workflow_id = ?1",
            rusqlite::params![workflow],
            |row| row.get(0),
        )
        .expect("the installed document");
    let set_document = |text: &str| {
        chain
            .connection()
            .execute(
                "UPDATE workflow_definitions SET definition_json = ?1 WHERE workflow_id = ?2",
                rusqlite::params![text, workflow],
            )
            .expect("the document is written");
    };
    let text = chain.node_error(run, "a");
    let position = chain.position();
    let version: i64 = chain.rows("PRAGMA user_version");

    set_document("this is not a definition");
    let error = chain
        .service
        .submit_rearm(chain.root, grant_id(1), 0, 1_300)
        .expect_err("the rearm ends with the read's error");
    assert!(
        matches!(error, kr_automation::AutomationError::JsonError(_)),
        "{error:?}"
    );
    let budget = chain
        .service
        .store()
        .get_budget(chain.root)
        .unwrap()
        .unwrap();
    assert!(budget.exhausted);
    assert_eq!(budget.generation, 0);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    assert_eq!(chain.node_error(run, "a"), text);
    assert_eq!(chain.position(), position);
    assert_eq!(chain.rows("PRAGMA user_version"), version);

    set_document(&document);
    chain.rearm(1_400);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(
        chain.generation(run),
        0,
        "the run holds a node that needs a session"
    );
    assert_eq!(chain.node_error(run, "a"), text);
    assert_eq!(
        chain
            .service
            .store()
            .get_budget(chain.root)
            .unwrap()
            .unwrap()
            .generation,
        1
    );
}
