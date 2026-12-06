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
    ActionOutcome, ActionRunner, AuthoritySource, AutomationService, Cancellation, CausalBudget,
    Dispatch, GrantStanding, ManualClock, create_workflow_definition,
};
use kr_protocol::automation::{
    EdgeCondition, NodeStatus, WorkflowActionKind, WorkflowDefinition, WorkflowEdge,
    WorkflowEnableParams, WorkflowInstallParams, WorkflowPauseParams, WorkflowRunParams,
    WorkflowRunStatus,
};
use kr_protocol::ids::{ActionId, CausalRootId, GrantId, WorkflowId, WorkflowRunId};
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
    host_running(sessions, Arc::clone(runner) as Arc<dyn ActionRunner>, clock)
}

fn host_running(
    sessions: u64,
    runner: Arc<dyn ActionRunner>,
    clock: &Arc<ManualClock>,
) -> kr_automation::Host {
    kr_automation::Host {
        environment_id: common::environment(),
        runner,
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
/// index, with the text each leaves) in place of running it. `setup` is SQL that the journal
/// connection runs once the runs are admitted and before the first of them executes (`{root}` names
/// the chain's root); `unread_consumer` installs the workflow that the target's materialised event
/// triggers without reading that event; `hold_place` keeps the execution place of a planted run.
struct Plan {
    sessions: u64,
    nodes: &'static [(&'static str, WorkflowActionKind)],
    actions_left: Option<u64>,
    continuation: bool,
    second: bool,
    late_ms: Option<u64>,
    pause_target: bool,
    plant: Vec<Plant>,
    setup: &'static str,
    unread_consumer: bool,
    hold_place: bool,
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
        setup: "",
        unread_consumer: false,
        hold_place: false,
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
    /// The handle whose drop gives the planted run's execution place back, when the plan keeps it.
    held: Option<kr_automation::StartedRun>,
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
    if plan.continuation || plan.unread_consumer {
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
    let mut held = None;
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
        if plan.hold_place {
            held = Some(first);
        } else {
            drop(first);
        }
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
    if !plan.setup.is_empty() {
        rusqlite::Connection::open(journal.path().join(kr_automation::store::WORKFLOW_DB_NAME))
            .expect("the journal opens")
            .execute_batch(&plan.setup.replace("{root}", &root.to_string()))
            .expect("the setup applies");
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
        held,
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

    fn budget(&self) -> CausalBudget {
        self.service
            .store()
            .get_budget(self.root)
            .unwrap()
            .expect("the chain's budget")
    }

    /// How many `RunSettled` events say that `run_id` paused.
    fn paused_settlements(&self, run_id: WorkflowRunId) -> i64 {
        self.rows(&format!(
            "SELECT COUNT(*) FROM outbox_events WHERE event_type = 'workflow.run_settled' \
             AND payload_json LIKE '%\"run_id\":\"{run_id}\"%' \
             AND payload_json LIKE '%\"status\":\"paused\"%'"
        ))
    }

    /// Plants a run of the chain through the journal connection, with one receipt for each node
    /// named: the way an earlier release or a restart leaves a run, which the engine cannot make.
    /// `seed` gives the run its identifier.
    fn plant_run(
        &self,
        seed: u32,
        workflow: WorkflowId,
        revision: u64,
        status: WorkflowRunStatus,
        generation: u64,
        receipts: &[(&str, NodeStatus, Option<&str>)],
    ) -> WorkflowRunId {
        let ident = |tag: u8, n: u32| {
            let mut bytes = [tag; 16];
            bytes[12..].copy_from_slice(&n.to_be_bytes());
            Uuid::from_bytes(bytes)
        };
        let run_id = WorkflowRunId::new(ident(0xE0, seed));
        let waiting = matches!(status, WorkflowRunStatus::Pending);
        let ended = matches!(
            status,
            WorkflowRunStatus::Paused | WorkflowRunStatus::Completed
        )
        .then_some(1_150_i64);
        let connection = self.connection();
        connection
            .execute(
                "INSERT INTO workflow_runs (
                    run_id, workflow_id, revision, trigger_event_id, causal_root_id, generation,
                    depth, parent_run_id, parent_node_id, status, started_at_ms, ended_at_ms,
                    deadline_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, NULL, NULL, ?7, 1100, ?8, ?9)",
                rusqlite::params![
                    run_id.to_string(),
                    workflow.to_string(),
                    i64::try_from(revision).expect("a stored revision"),
                    format!("evt-planted-{seed}"),
                    self.root.to_string(),
                    i64::try_from(generation).expect("a stored generation"),
                    status.as_str(),
                    ended,
                    if waiting { 0_i64 } else { 3_600_000_i64 },
                ],
            )
            .expect("the run is planted");
        for (index, (node_id, node_status, error)) in receipts.iter().enumerate() {
            let action = ActionId::new(ident(0xF0, seed * 16 + index as u32));
            connection
                .execute(
                    "INSERT INTO node_receipts (
                        run_id, node_id, action_id, causal_parent, status, error_json, started_at_ms
                    ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, 1100)",
                    rusqlite::params![
                        run_id.to_string(),
                        node_id,
                        action.to_string(),
                        node_status.as_str(),
                        error,
                    ],
                )
                .expect("the receipt is planted");
        }
        run_id
    }

    /// The same chain after a restart of the host: its journal is opened again.
    fn reopened(self, sessions: u64) -> Chain {
        let Chain {
            service,
            runner,
            clock,
            journal,
            root,
            run_id,
            second_run_id,
            target,
            held,
        } = self;
        drop(held);
        drop(service);
        let service = Arc::new(
            AutomationService::open(journal.path(), host(sessions, &runner, &clock))
                .expect("the journal reopens"),
        );
        Chain {
            service,
            runner,
            clock,
            journal,
            root,
            run_id,
            second_run_id,
            target,
            held: None,
        }
    }
}

/// Takes the handle of the run of `workflow` out of `handles`.
fn take_handle(
    service: &AutomationService,
    handles: &mut Vec<kr_automation::StartedRun>,
    workflow: WorkflowId,
) -> kr_automation::StartedRun {
    let index = handles
        .iter()
        .position(|started| {
            service
                .store()
                .get_run_record(started.run_id())
                .unwrap()
                .expect("recorded")
                .workflow_id
                == workflow
        })
        .expect("a run of the workflow");
    handles.remove(index)
}

/// A runner that holds the node named `slow` until the case lets it go, and records every node
/// it is asked for like [`Counting`].
struct Gated {
    counting: Arc<Counting>,
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

impl ActionRunner for Gated {
    fn cancel(&self, _dispatch: &Dispatch<'_>) -> Cancellation {
        Cancellation::Unsupported
    }

    fn execute(
        &self,
        dispatch: &Dispatch<'_>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = kr_automation::Result<ActionOutcome>> + Send>,
    > {
        let gated = dispatch.node.node_id == "slow";
        let inner = self.counting.execute(dispatch);
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            if gated {
                entered.add_permits(1);
                release
                    .acquire()
                    .await
                    .expect("the gate stays open")
                    .forget();
            }
            inner.await
        })
    }
}

/// What a refusal of the chain's action allowance leaves in a node's receipt, from the budget's
/// own text.
fn action_refusal(root: CausalRootId) -> String {
    let mut budget = CausalBudget::new(root, 0, kr_automation::Inherited::DEFAULTS);
    budget.total_actions = budget.max_actions;
    budget
        .reserve_action(0, 1_000)
        .expect_err("an action the chain does not allow")
        .to_string()
}

/// What a refusal of the chain's elapsed lifetime leaves in a node's receipt.
fn lifetime_refusal(root: CausalRootId) -> String {
    let mut budget = CausalBudget::new(root, 0, kr_automation::Inherited::DEFAULTS);
    budget.max_lifetime_ms = 5_000;
    budget
        .reserve_action(0, 7_000)
        .expect_err("a lifetime the chain does not allow")
        .to_string()
}

/// Takes every wake that is stored on `notify`, so that a later poll finds only what came after.
async fn take_stored_wakes(notify: &tokio::sync::Notify) {
    while tokio::time::timeout(std::time::Duration::from_millis(50), notify.notified())
        .await
        .is_ok()
    {}
}

/// Whether a wake is stored on `notify` or comes at once.
async fn woken(notify: &tokio::sync::Notify) -> bool {
    tokio::time::timeout(std::time::Duration::from_millis(50), notify.notified())
        .await
        .is_ok()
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
        ..two_notices()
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
        ..two_notices()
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
        ..two_notices()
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
        ..two_notices()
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
///
/// `rearm` makes the rearm and answers it: the case does it, so that what it claims of the run
/// right after the rearm is asserted in the case's own body.
async fn assert_left_alone(
    chain: &Chain,
    paused: &[(&str, &str)],
    rearm: impl FnOnce() -> kr_automation::Rearmed,
) {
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
    let mut rearmed = rearm();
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
        ..two_notices()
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
    // A second run of the chain, paused at the session node with the budget's lifetime text. The
    // engine cannot make it: the first refusal of a generation exhausts the chain, and every
    // later reservation is refused for that, so two reasons never come from the engine in one
    // generation. The decision to leave it is the node's kind and the budget row, not its text.
    let lifetime = lifetime_refusal(chain.root);
    let planted = chain.plant_run(
        1,
        chain.target.workflow_id,
        chain.target.revision.get(),
        WorkflowRunStatus::Paused,
        0,
        &[
            ("m", NodeStatus::Success, None),
            ("s", NodeStatus::Paused, Some(&lifetime)),
        ],
    );
    let position = chain.position();
    assert_left_alone(&chain, &[("s", "paused")], || {
        let rearmed = chain.rearm(1_300);
        assert_eq!(
            chain.status(chain.run_id),
            WorkflowRunStatus::Paused,
            "the rearm leaves the run paused: nothing can give it a session"
        );
        rearmed
    })
    .await;
    assert_eq!(chain.status(planted), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(planted), 0);
    assert_eq!(chain.node(planted, "s"), NodeStatus::Paused);
    assert_eq!(chain.node_error(planted, "s"), Some(lifetime));
    assert_eq!(chain.events_of_run_after(position, planted), 0);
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
        ..two_notices()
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
    assert_left_alone(&chain, &[("a", "paused"), ("b", "pending")], || {
        let rearmed = chain.rearm(1_300);
        assert_eq!(
            chain.status(chain.run_id),
            WorkflowRunStatus::Paused,
            "the rearm leaves the run paused: its later node needs a session nothing can give"
        );
        rearmed
    })
    .await;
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
/// The chain has a run waiting for a slot when it is first rearmed, and the rearm moves it to the
/// new generation. The same rearm resumes the paused run to pending, and the chain runs out again
/// before either starts. The second rearm moves both pending runs to the generation it leaves, so
/// the paused run that starts after it reserves in the new budget and completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_run_waiting_for_a_slot_is_moved_to_the_new_generation() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    let waiting = chain.plant_run(
        1,
        chain.target.workflow_id,
        chain.target.revision.get(),
        WorkflowRunStatus::Pending,
        0,
        &[
            ("a", NodeStatus::Pending, None),
            ("b", NodeStatus::Pending, None),
        ],
    );
    assert_eq!(chain.generation(waiting), 0);
    chain.rearm(1_300);
    assert_eq!(
        chain.generation(waiting),
        1,
        "the waiting run moved with the chain"
    );
    assert_eq!(
        chain.status(run),
        WorkflowRunStatus::Pending,
        "the first rearm resumed the run, which has not started"
    );
    assert_eq!(chain.generation(run), 1);
    chain.run_out();

    chain.rearm_leaving(1, 1_400);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.status(waiting), WorkflowRunStatus::Pending);
    assert_eq!(
        chain.generation(run),
        2,
        "the pending run moved with the chain"
    );
    assert_eq!(chain.generation(waiting), 2);
    let mut started = chain.start_all(1_500);
    assert_eq!(started.len(), 2, "both pending runs start");
    let handle = started
        .iter()
        .position(|started| started.run_id() == run)
        .expect("the resumed run starts");
    let ran = chain
        .service
        .execute(started.remove(handle))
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

/// What the engine leaves in a node's receipt when the grant it reads before the dispatch is
/// refused: the authority's own error, written with `to_string` as the engine writes it.
fn grant_refusal(_root: CausalRootId) -> String {
    common::standing(grant_id(1), GrantStanding::Revoked)
        .grant(grant_id(1), 1_000)
        .expect_err("a revoked grant is refused")
        .to_string()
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

/// Whether the target's installed definition holds a node that creates a session.
fn holds_a_session_node(chain: &Chain) -> bool {
    chain
        .service
        .store()
        .get_definition(chain.target.workflow_id, chain.target.revision.get())
        .unwrap()
        .expect("the definition")
        .definition
        .nodes
        .iter()
        .any(|node| kr_automation::definition::creates_session(node.action_kind))
}

/// KR-REQ-25.17: a run paused at a session reservation is resumed where the chain admits a session.
///
/// The chain admits one session. The run's first node takes it and the second is refused for the
/// session ceiling. After the rearm the run goes on from the second node and takes the session
/// the new budget gives it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_resumes_a_run_paused_at_a_session_reservation() {
    let chain = paused_chain(&Plan {
        nodes: &[
            ("a", WorkflowActionKind::RunTests),
            ("b", WorkflowActionKind::RunTests),
        ],
        actions_left: None,
        setup: "UPDATE causal_budgets SET max_sessions = 1 WHERE causal_root_id = '{root}'",
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "a"), NodeStatus::Success);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "b")
            .expect("the refusal is recorded")
            .contains("created sessions"),
        "the refusal is the session ceiling's"
    );
    assert!(chain.budget().exhausted);

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
    let mut started = chain.start_all(1_400);
    assert_eq!(started.len(), 1);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(chain.runner.calls(), ["r", "a", "b"]);
    let budget = chain.budget();
    assert_eq!(
        budget.created_sessions, 1,
        "the new budget gave the session"
    );
    assert!(!budget.exhausted);
}

/// KR-REQ-25.17: a run with a session node still to come goes on where the chain admits a session.
///
/// An action ceiling paused the run at a plain node and a session node follows it. The chain
/// admits sessions, so the rearm resumes the run and it completes, session node included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_run_with_a_session_node_still_to_come_goes_on_where_the_chain_admits_one() {
    let chain = paused_chain(&Plan {
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
            ("c", WorkflowActionKind::RunTests),
        ],
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert_eq!(chain.node(run, "c"), NodeStatus::Pending);
    assert!(holds_a_session_node(&chain));

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    let mut started = chain.start_all(1_400);
    assert_eq!(started.len(), 1);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(chain.runner.calls(), ["r", "a", "b", "c"]);
}

/// KR-REQ-25.17, KR-REQ-25.19: a resumed run that meets the ceiling again pauses again, and the
/// chain raises a second item of the limit.
///
/// The run has three nodes and an allowance of one. After the rearm it goes on from the second
/// node, is refused at the third, and pauses in the new generation. The rearm resets the count of
/// actions and keeps the ceiling, so the case plants the count again to give the new generation an
/// allowance of one too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_run_that_meets_the_ceiling_again_pauses_in_the_new_generation() {
    let chain = paused_chain(&Plan {
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
            ("c", WorkflowActionKind::AttentionNotice),
        ],
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert_eq!(chain.causal_limit_rows(), 1);

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
    let mut budget = chain.budget();
    budget.total_actions = budget.max_actions - 1;
    chain.service.store().save_budget(&budget).unwrap();
    let mut started = chain.start_all(1_400);
    assert_eq!(started.len(), 1);
    let _ = chain.service.execute(started.remove(0)).await;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 1);
    assert_eq!(chain.node(run, "b"), NodeStatus::Success);
    assert_eq!(chain.node(run, "c"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "c")
            .expect("the refusal is recorded")
            .contains("causal limit exhausted"),
    );
    assert_eq!(chain.runner.calls(), ["r", "a", "b"]);
    let budget = chain.budget();
    assert_eq!(budget.generation, 1);
    assert!(budget.exhausted);
    assert_eq!(
        chain.causal_limit_rows(),
        2,
        "the second ceiling raised a row"
    );
}

/// KR-REQ-25.17: a run that waits for a slot in a chain that admits no session keeps its old
/// generation when the run holds a session node.
///
/// A waiting run whose definition holds a session node would reserve a session in the new
/// generation and exhaust the chain again. The rearm leaves it where it is. It pauses alone, with
/// the stale-generation text, when it starts, and the continuation the rearm admits completes on
/// the new budget. It passes before the rearm moves any waiting run, so it is a control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_run_with_a_session_node_in_a_chain_that_admits_no_session_keeps_its_old_generation()
 {
    let chain = paused_chain(&Plan {
        sessions: 0,
        nodes: &[
            ("m", WorkflowActionKind::MaterializeChangeset),
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::RunTests),
        ],
        continuation: true,
        ..two_notices()
    })
    .await;
    let waiting = chain.plant_run(
        1,
        chain.target.workflow_id,
        chain.target.revision.get(),
        WorkflowRunStatus::Pending,
        0,
        &[
            ("m", NodeStatus::Pending, None),
            ("a", NodeStatus::Pending, None),
            ("b", NodeStatus::Pending, None),
        ],
    );
    assert_eq!(chain.status(waiting), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(waiting), 0);
    assert!(holds_a_session_node(&chain));
    assert_eq!(chain.kept_continuations(), 1);
    let limits = chain.causal_limit_rows();

    let mut rearmed = chain.rearm(1_300);
    let continuation = rearmed.started.remove(0);
    let continuation_id = continuation.run_id();
    assert_eq!(chain.status(waiting), WorkflowRunStatus::Pending);
    assert_eq!(
        chain.generation(waiting),
        0,
        "the waiting run is left behind"
    );
    let handles = chain.start_all(1_400);
    assert_eq!(handles.len(), 1, "only the waiting run starts");
    for handle in handles {
        let _ = chain.service.execute(handle).await;
    }
    assert_eq!(chain.status(waiting), WorkflowRunStatus::Paused);
    let text = chain
        .node_error(waiting, "m")
        .expect("the pause is recorded");
    assert!(
        text.contains(&format!(
            "stale causal generation 0 rejected against budget generation 1 for root {}",
            chain.root
        )),
        "{text}"
    );
    assert!(
        !kr_automation::error::is_chain_refusal(&text, chain.root),
        "a stale generation is no refusal of the chain's budget, so no rearm resumes the run"
    );
    let ran = chain
        .service
        .execute(continuation)
        .await
        .expect("the continuation runs");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(chain.generation(continuation_id), 1);
    assert!(!chain.budget().exhausted, "the new budget was not spent");
    assert_eq!(chain.causal_limit_rows(), limits, "no second limit row");
}

/// KR-REQ-25.17: a running run whose session node was claimed before the rearm keeps its old
/// generation, and a running run with no session node moves with the chain.
///
/// The host admits no session. One run has claimed its session node and has not yet reserved: the
/// window between the claim and the reservation. The rearm must not move it, or its reservation
/// would exhaust the chain again. Another running run with no session node is moved to the new
/// generation, and the continuation completes on the new budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_run_with_a_session_node_claimed_before_the_rearm_keeps_its_old_generation() {
    let runner = Arc::new(Counting::default());
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = Arc::new(
        AutomationService::open(journal.path(), host(0, &runner, &clock))
            .expect("the journal opens"),
    );
    let root_def = definition(
        20,
        "root",
        "manual",
        &[("r", WorkflowActionKind::CaptureChangeset)],
    );
    let session_def = definition(
        24,
        "held-session",
        "changeset.captured",
        &[("s", WorkflowActionKind::RunTests)],
    );
    let plain_def = definition(
        25,
        "held-plain",
        "changeset.captured",
        &[("n", WorkflowActionKind::AttentionNotice)],
    );
    let producer_def = definition(
        26,
        "producer",
        "changeset.captured",
        &[("m", WorkflowActionKind::MaterializeChangeset)],
    );
    let refused_def = definition(
        22,
        "refused",
        "changeset.materialized",
        &[("c", WorkflowActionKind::AttentionNotice)],
    );
    for def in [
        &root_def,
        &session_def,
        &plain_def,
        &producer_def,
        &refused_def,
    ] {
        install_and_enable(&service, def, 1_000);
    }
    let root = service
        .submit_run(&run_params(&root_def, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    // One pass reads the root's event and admits the two held runs and the producer, so that
    // the producer's own event is read only later, after the chain is out of budget.
    let mut admitted = service.admit_triggers(1_100);
    assert!(admitted.stopped.is_none(), "{:?}", admitted.stopped);
    assert_eq!(admitted.started.len(), 3, "{:?}", admitted.decisions);
    let producer = take_handle(&service, &mut admitted.started, producer_def.workflow_id);
    let held_session = take_handle(&service, &mut admitted.started, session_def.workflow_id);
    let held_plain = take_handle(&service, &mut admitted.started, plain_def.workflow_id);
    let session_run = held_session.run_id();
    let plain_run = held_plain.run_id();
    service
        .execute(producer)
        .await
        .expect("the producer settles and writes its event");
    assert!(
        service
            .store()
            .claim_node_for_dispatch(session_run, "s")
            .unwrap(),
        "the session node is claimed"
    );
    // The chain runs its allowance out at the store, as a reservation of a node does.
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.total_actions = budget.max_actions - 1;
    service.store().save_budget(&budget).unwrap();
    service
        .store()
        .reserve_budget_action(root, 0, 0, 1_150)
        .expect("the last action of the allowance");
    service
        .store()
        .reserve_budget_action(root, 0, 0, 1_150)
        .expect_err("the allowance is out");
    let decisions = service.admit_triggers(1_200).decisions;
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    decisions[0]
        .outcome
        .as_ref()
        .expect_err("the chain refuses the producer's descendant");
    let chain = Chain {
        service,
        runner,
        clock,
        journal,
        root,
        run_id: session_run,
        second_run_id: Some(plain_run),
        target: session_def,
        held: None,
    };
    assert_eq!(chain.node(session_run, "s"), NodeStatus::Running);
    assert_eq!(chain.status(session_run), WorkflowRunStatus::Running);
    assert_eq!(chain.status(plain_run), WorkflowRunStatus::Running);
    assert!(chain.budget().exhausted);
    assert_eq!(chain.kept_continuations(), 1);
    let limits = chain.causal_limit_rows();

    let mut rearmed = chain.rearm(1_300);
    let continuation = rearmed.started.remove(0);
    let continuation_id = continuation.run_id();
    assert_eq!(chain.status(session_run), WorkflowRunStatus::Running);
    assert_eq!(
        chain.generation(session_run),
        0,
        "the run that holds a claimed session node is left behind"
    );
    assert_eq!(
        chain.generation(plain_run),
        1,
        "the running run with no session node moves with the chain"
    );
    // The held run's reservation, made as the engine makes it after the claim, reads the run's
    // own row: it meets the old generation, pauses the run alone and spends none of the new
    // budget.
    let refusal = chain
        .service
        .store()
        .reserve_node_budget(session_run, "s", chain.root, true, 0, 1_350)
        .expect_err("the stale generation is refused");
    let stale = format!(
        "stale causal generation 0 rejected against budget generation 1 for root {}",
        chain.root
    );
    assert!(refusal.to_string().contains(&stale), "{refusal}");
    assert_eq!(chain.status(session_run), WorkflowRunStatus::Paused);
    assert_eq!(chain.node(session_run, "s"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(session_run, "s")
            .expect("the pause is recorded")
            .contains(&stale)
    );
    assert!(!chain.budget().exhausted, "the new budget was not spent");
    let ran = chain
        .service
        .execute(continuation)
        .await
        .expect("the continuation runs");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(chain.generation(continuation_id), 1);
    assert!(!chain.budget().exhausted, "the new budget was not spent");
    assert_eq!(chain.causal_limit_rows(), limits, "no second limit row");
    drop((held_session, held_plain));
}

/// KR-REQ-25.17: a run whose definition or node cannot be found is left as it is, and the rest of
/// the rearm completes.
///
/// The host admits no session, so the rearm reads definitions. One paused run is of a revision no
/// definition holds. Another has a paused receipt for a node its definition does not have. A
/// third is an ordinary run that a ceiling paused. The first two stay as they were, and the third
/// is resumed, which shows that the selection ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_definition_or_node_skips_the_run_and_the_rearm_succeeds() {
    let chain = paused_chain(&Plan {
        sessions: 0,
        actions_left: None,
        plant: vec![(0, action_refusal)],
        ..two_notices()
    })
    .await;
    let resumable = chain.run_id;
    let text = chain.node_error(resumable, "a").expect("the ceiling text");
    let workflow = chain.target.workflow_id;
    let missing_revision = chain.plant_run(
        1,
        workflow,
        99,
        WorkflowRunStatus::Paused,
        0,
        &[
            ("a", NodeStatus::Paused, Some(&text)),
            ("b", NodeStatus::Pending, None),
        ],
    );
    let unknown_node = chain.plant_run(
        2,
        workflow,
        chain.target.revision.get(),
        WorkflowRunStatus::Paused,
        0,
        &[
            ("a", NodeStatus::Paused, Some(&text)),
            ("ghost", NodeStatus::Paused, Some(&text)),
        ],
    );
    assert!(
        chain
            .service
            .store()
            .get_definition(workflow, 99)
            .unwrap()
            .is_none(),
        "no definition holds that revision"
    );
    assert!(chain.budget().exhausted);
    for run in [resumable, missing_revision, unknown_node] {
        assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
        assert_eq!(chain.generation(run), 0);
    }

    let position = chain.position();
    let rearmed = chain
        .service
        .submit_rearm(chain.root, grant_id(1), 0, 1_300);
    assert!(
        rearmed.is_ok(),
        "the rearm succeeds and skips what it cannot decide for: {rearmed:?}"
    );
    for run in [missing_revision, unknown_node] {
        assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
        assert_eq!(chain.generation(run), 0);
        assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
        assert_eq!(chain.node_error(run, "a"), Some(text.clone()));
        assert_eq!(chain.events_of_run_after(position, run), 0);
    }
    assert_eq!(chain.node(missing_revision, "b"), NodeStatus::Pending);
    assert_eq!(chain.node(unknown_node, "ghost"), NodeStatus::Paused);
    assert_eq!(
        chain.status(resumable),
        WorkflowRunStatus::Pending,
        "the run the definition can decide for is resumed"
    );
    assert_eq!(chain.generation(resumable), 1);
}

/// KR-REQ-25.17: a run that an earlier rearm left behind stays paused.
///
/// An earlier release rearmed the chain to generation 1 and resumed nothing, and the chain ran out
/// again. The run it left at generation 0 is outside every later rearm, which selects only the
/// generation it leaves. The rearm resumes the run that paused in generation 1 and leaves the
/// older one as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_a_chain_rearm_left_behind_stays_paused() {
    let chain = paused_chain(&Plan {
        actions_left: None,
        plant: vec![(0, action_refusal)],
        ..two_notices()
    })
    .await;
    let stranded = chain.run_id;
    let text = chain.node_error(stranded, "a").expect("the ceiling text");
    let mut budget = chain.budget();
    budget.generation = 1;
    chain.service.store().save_budget(&budget).unwrap();
    let current = chain.plant_run(
        1,
        chain.target.workflow_id,
        chain.target.revision.get(),
        WorkflowRunStatus::Paused,
        1,
        &[
            ("a", NodeStatus::Paused, Some(&text)),
            ("b", NodeStatus::Pending, None),
        ],
    );
    let chain = chain.reopened(128);
    let budget = chain.budget();
    assert!(budget.exhausted);
    assert_eq!(budget.generation, 1);
    assert_eq!(budget.max_sessions, 10, "the budget a real root gets");

    chain.rearm_leaving(1, 1_300);
    assert_eq!(
        chain.status(current),
        WorkflowRunStatus::Pending,
        "the run of the generation the rearm leaves is resumed"
    );
    assert_eq!(chain.generation(current), 2);
    assert_eq!(chain.status(stranded), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(stranded), 0);
    assert_eq!(chain.node(stranded, "a"), NodeStatus::Paused);
    assert_eq!(chain.node_error(stranded, "a"), Some(text));
}

/// KR-REQ-25.17: an event written before the pause does not spend the new budget.
///
/// The paused run's first node settled and wrote an event that no one has read. After the rearm
/// has resumed the run into the new generation, the trigger that reads the old event admits its
/// descendant in the generation the event was written in: refused as late, no workflow paused
/// and the new budget as the rearm left it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unread_success_event_from_before_the_pause_does_not_spend_the_new_budget() {
    let chain = paused_chain(&Plan {
        nodes: &[
            ("m", WorkflowActionKind::MaterializeChangeset),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
        unread_consumer: true,
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "m"), NodeStatus::Success);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);

    let rearmed = chain.rearm(1_300);
    assert!(rearmed.started.is_empty(), "nothing is kept for the chain");
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
    let before = chain.budget();
    let admitted = chain.service.admit_triggers(1_400);
    assert_eq!(admitted.decisions.len(), 1, "{:?}", admitted.decisions);
    assert!(
        admitted.decisions[0].outcome.is_err(),
        "the descendant of an old event is refused as late"
    );
    assert!(admitted.started.is_empty());
    assert!(
        !chain.service.store().is_paused(workflow_id(22), 1).unwrap(),
        "the refusal does not pause the workflow"
    );
    let after = chain.budget();
    assert!(!after.exhausted);
    assert_eq!(after.generation, 1);
    assert_eq!(after.total_actions, before.total_actions);
    assert_eq!(after.total_runs, before.total_runs);
}

/// KR-REQ-25.17: an event produced after the resume is admitted in the new generation.
///
/// The run's second node is the one that produces the event and the one that was refused. After
/// the rearm the run goes on and completes, and the trigger that reads its event admits the
/// descendant in the new generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_success_event_produced_after_the_resume_is_admitted_in_the_new_generation() {
    let chain = paused_chain(&Plan {
        nodes: &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("m", WorkflowActionKind::MaterializeChangeset),
        ],
        unread_consumer: true,
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "a"), NodeStatus::Success);
    assert_eq!(chain.node(run, "m"), NodeStatus::Paused);

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    let mut started = chain.start_all(1_400);
    assert_eq!(started.len(), 1);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    let admitted = chain.service.admit_triggers(1_500);
    assert_eq!(admitted.decisions.len(), 1, "{:?}", admitted.decisions);
    admitted.decisions[0]
        .outcome
        .as_ref()
        .expect("the descendant is admitted");
    assert_eq!(admitted.started.len(), 1);
    assert_eq!(chain.generation(admitted.started[0].run_id()), 1);
}

/// KR-REQ-25.17: a run that is between two nodes when the chain is rearmed goes on in the new
/// generation.
///
/// A sibling run is held at its first node while the target run exhausts the chain. The rearm
/// comes while the sibling still executes, and the sibling's next reservation is met by the new
/// budget: the run completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_executing_a_node_when_the_chain_is_rearmed_goes_on_in_the_new_generation() {
    let counting = Arc::new(Counting::default());
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gated = Arc::new(Gated {
        counting: Arc::clone(&counting),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = Arc::new(
        AutomationService::open(journal.path(), host_running(128, gated, &clock))
            .expect("the journal opens"),
    );
    let root_def = definition(
        20,
        "root",
        "manual",
        &[("r", WorkflowActionKind::CaptureChangeset)],
    );
    let target = definition(
        21,
        "target",
        "changeset.captured",
        &[
            ("a", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
    );
    let sibling = definition(
        23,
        "sibling",
        "changeset.captured",
        &[
            ("slow", WorkflowActionKind::AttentionNotice),
            ("b", WorkflowActionKind::AttentionNotice),
        ],
    );
    for def in [&root_def, &target, &sibling] {
        install_and_enable(&service, def, 1_000);
    }
    let root = service
        .submit_run(&run_params(&root_def, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    let mut admitted = service.admit_triggers(1_100);
    assert_eq!(admitted.started.len(), 2, "{:?}", admitted.decisions);
    let target_handle = take_handle(&service, &mut admitted.started, target.workflow_id);
    let sibling_handle = take_handle(&service, &mut admitted.started, sibling.workflow_id);
    let target_run = target_handle.run_id();
    let sibling_run = sibling_handle.run_id();
    // The sibling's first node and the target's first node take the allowance; the target's
    // second node is refused.
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.total_actions = budget.max_actions - 2;
    service.store().save_budget(&budget).unwrap();
    let chain = Chain {
        service: Arc::clone(&service),
        runner: counting,
        clock,
        journal,
        root,
        run_id: target_run,
        second_run_id: Some(sibling_run),
        target,
        held: None,
    };

    // The join has a bound of its own: when the sibling returns before its gated node starts,
    // nothing opens `entered`, and the case fails here instead of waiting without an end.
    let joined = async {
        tokio::join!(service.execute(sibling_handle), async {
            entered
                .acquire()
                .await
                .expect("the sibling's first node starts")
                .forget();
            let _ = service.execute(target_handle).await;
            assert_eq!(chain.status(target_run), WorkflowRunStatus::Paused);
            assert!(chain.budget().exhausted);
            assert_eq!(chain.node(sibling_run, "slow"), NodeStatus::Running);
            chain.rearm(1_300);
            release.add_permits(1);
        })
    };
    let (sibling_result, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), joined)
        .await
        .expect("the sibling's gated node starts and both runs end within the bound");
    let _ = sibling_result;
    assert_eq!(
        chain.status(sibling_run),
        WorkflowRunStatus::Completed,
        "the sibling's second reservation was met by the new budget"
    );
    assert_eq!(chain.generation(sibling_run), 1);
    let budget = chain.budget();
    assert_eq!(budget.generation, 1);
    assert!(!budget.exhausted);
}

/// KR-REQ-25.17: a resumed run waits while its workflow's running slots are full.
///
/// The workflow already has as many runs running as it may. The rearm resumes the paused run to
/// pending and the dispatcher leaves it there. It starts when a slot frees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_run_waits_for_its_workflows_running_limit() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    let busy: Vec<WorkflowRunId> = (1..=4)
        .map(|seed| {
            chain.plant_run(
                seed,
                chain.target.workflow_id,
                chain.target.revision.get(),
                WorkflowRunStatus::Running,
                0,
                &[("a", NodeStatus::Running, None)],
            )
        })
        .collect();

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert!(chain.start_all(1_400).is_empty(), "no slot is free");
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    chain
        .connection()
        .execute(
            "UPDATE workflow_runs SET status = 'completed', ended_at_ms = 1450 WHERE run_id = ?1",
            rusqlite::params![busy[0].to_string()],
        )
        .expect("a slot frees");
    let mut started = chain.start_all(1_500);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].run_id(), run);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
}

/// KR-REQ-25.17: a run of a paused revision is resumed to pending and starts when the owner
/// enables the revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_of_a_paused_revision_is_resumed_to_pending_and_starts_when_the_owner_enables_it() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    chain
        .service
        .submit_pause(
            &WorkflowPauseParams {
                workflow_id: chain.target.workflow_id,
                revision: chain.target.revision,
                reason: Nullable::null(),
            },
            1_250,
        )
        .expect("the workflow pauses");

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert!(chain.start_all(1_400).is_empty(), "the revision is paused");
    chain
        .service
        .submit_enable(
            &WorkflowEnableParams {
                workflow_id: chain.target.workflow_id,
                revision: chain.target.revision,
            },
            1_450,
        )
        .expect("the owner enables the revision");
    let mut started = chain.start_all(1_500);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].run_id(), run);
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
}

/// KR-REQ-25.17: waiting runs of one workflow with equal start times start in the order they were
/// admitted, whatever order their identifiers sort in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_runs_with_equal_start_times_start_in_the_order_they_were_admitted() {
    let chain = paused_chain(&two_notices()).await;
    let waiting = |seed| {
        chain.plant_run(
            seed,
            chain.target.workflow_id,
            chain.target.revision.get(),
            WorkflowRunStatus::Pending,
            0,
            &[
                ("a", NodeStatus::Pending, None),
                ("b", NodeStatus::Pending, None),
            ],
        )
    };
    let first = waiting(2);
    let second = waiting(1);
    assert!(
        second.to_string() < first.to_string(),
        "the order of identifiers is the other order"
    );
    let started: Vec<WorkflowRunId> = chain
        .start_all(1_400)
        .iter()
        .map(kr_automation::StartedRun::run_id)
        .collect();
    assert_eq!(started, [first, second]);
}

/// A chain whose paused run's execution place is still held by the case.
fn held_plan() -> Plan {
    Plan {
        actions_left: None,
        plant: vec![(0, action_refusal)],
        hold_place: true,
        ..two_notices()
    }
}

/// KR-REQ-25.17: a rearm that comes while the old execution still holds the run leaves the run
/// waiting, writes nothing and starts it when the place is given back.
///
/// The run is resumed in the new generation while the case still holds the handle that kept its
/// place. A pass of the dispatcher finds the place taken and leaves the run: no change is written,
/// no further pass is due before an outside wake, and no error is reported. Giving the place back
/// is the wake, and the next pass starts the run with a fresh deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_while_the_old_execution_still_holds_the_run_starts_it_when_the_place_is_given_back()
 {
    let mut chain = paused_chain(&held_plan()).await;
    let run = chain.run_id;
    assert!(chain.held.is_some(), "the case holds the run's place");
    let wake = chain.service.events();

    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert_eq!(chain.generation(run), 1);
    take_stored_wakes(&wake).await;
    let changes = chain.service.store().changes();
    let counter = *changes.borrow();
    let position = chain.position();
    let row = |chain: &Chain| -> (String, i64, i64) {
        chain
            .connection()
            .query_row(
                "SELECT status, started_at_ms, deadline_ms FROM workflow_runs WHERE run_id = ?1",
                rusqlite::params![run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the run's row")
    };
    let before = row(&chain);

    let pass = chain.service.start_queued(1_400);
    assert!(pass.stopped.is_none(), "{:?}", pass.stopped);
    assert!(pass.started.is_empty(), "the held run is not started");
    assert_eq!(*changes.borrow(), counter, "the held pass wrote nothing");
    assert_eq!(row(&chain), before);
    assert_eq!(chain.position(), position);
    assert!(!woken(&wake).await, "no second pass is due");

    drop(chain.held.take());
    assert!(woken(&wake).await, "the give-back wakes the dispatcher");
    let mut started = chain.start_all(1_500);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].run_id(), run);
    assert!(row(&chain).2 > 1_500, "the run has a fresh deadline");
    let ran = chain
        .service
        .execute(started.remove(0))
        .await
        .expect("the run goes on");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
}

/// KR-REQ-25.17: a waiting run whose place is held is left for the next wake, not reported as a
/// stopped pass.
///
/// The run is made waiting by the journal, as a restart leaves a run, while the case still holds
/// the handle that kept its place. The pass leaves it, with no error, and starts it once the place
/// is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_run_whose_place_is_held_is_left_for_the_next_wake() {
    let mut chain = paused_chain(&held_plan()).await;
    let run = chain.run_id;
    chain
        .connection()
        .execute_batch(&format!(
            "UPDATE workflow_runs SET status = 'pending', ended_at_ms = NULL, deadline_ms = 0 \
             WHERE run_id = '{run}'; \
             UPDATE node_receipts SET status = 'pending', error_json = NULL, ended_at_ms = NULL \
             WHERE run_id = '{run}' AND status = 'paused';"
        ))
        .expect("the run waits");

    let pass = chain.service.start_queued(1_400);
    assert!(pass.stopped.is_none(), "{:?}", pass.stopped);
    assert!(pass.started.is_empty());
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    drop(chain.held.take());
    let started = chain.start_all(1_500);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].run_id(), run);
}

/// KR-REQ-25.17: a resume that takes a workflow past its pending limit pauses nothing, and the next
/// trigger pauses the revision.
///
/// The workflow's running slots are full and 100 runs already wait. The rearm resumes one more
/// without an admission check: 101 wait, no admission is recorded and no revision pauses. A new
/// trigger of the workflow then meets the limit and pauses the revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_that_takes_a_workflow_past_the_pending_limit_pauses_nothing_and_the_next_trigger_pauses_the_revision()
 {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    let workflow = chain.target.workflow_id;
    let revision = chain.target.revision.get();
    for seed in 1..=4 {
        chain.plant_run(
            seed,
            workflow,
            revision,
            WorkflowRunStatus::Running,
            0,
            &[("a", NodeStatus::Running, None)],
        );
    }
    for seed in 10..110 {
        chain.plant_run(
            seed,
            workflow,
            revision,
            WorkflowRunStatus::Pending,
            0,
            &[("a", NodeStatus::Pending, None)],
        );
    }
    let store = chain.service.store();
    let waiting = || {
        chain.rows(&format!(
            "SELECT COUNT(*) FROM workflow_runs WHERE workflow_id = '{workflow}' \
             AND status = 'pending'"
        ))
    };
    assert_eq!(waiting(), 100);
    let admissions = chain.rows("SELECT COUNT(*) FROM run_admissions");

    let rearmed = chain.rearm(1_300);
    assert_eq!(waiting(), 101, "the resumed run joins the queue");
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
    assert!(rearmed.started.is_empty());
    assert!(!store.is_paused(workflow, revision).unwrap());
    assert_eq!(
        chain.rows("SELECT COUNT(*) FROM run_admissions"),
        admissions
    );

    let error = chain
        .service
        .submit_run(&run_params(&chain.target, "evt-next"), 1_400)
        .await
        .expect_err("the queue is full");
    assert!(
        matches!(
            error,
            kr_automation::AutomationError::PendingLimitExceeded { .. }
        ),
        "{error:?}"
    );
    assert!(
        store.is_paused(workflow, revision).unwrap(),
        "the revision is paused by the trigger that met the limit"
    );
}

/// KR-REQ-25.17: a rearm that fails inside the resume leaves everything as it was.
///
/// The journal refuses the update that sets a paused run to pending. The rearm ends with that
/// error, and the budget, the version, the event stream and the run and node rows are as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_that_fails_inside_the_resume_leaves_everything_as_it_was() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    chain
        .connection()
        .execute_batch(
            "CREATE TRIGGER planted_resume_failure BEFORE UPDATE OF status ON workflow_runs \
             WHEN OLD.status = 'paused' AND NEW.status = 'pending' \
             BEGIN SELECT RAISE(ABORT, 'planted resume failure'); END;",
        )
        .expect("the trigger is planted");
    let text = chain.node_error(run, "b");
    let position = chain.position();
    let version = chain.rows("PRAGMA user_version");

    let error = chain
        .service
        .submit_rearm(chain.root, grant_id(1), 0, 1_300)
        .expect_err("the rearm fails inside the resume");
    assert!(
        error.to_string().contains("planted resume failure"),
        "{error:?}"
    );
    let budget = chain.budget();
    assert!(budget.exhausted);
    assert_eq!(budget.generation, 0);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert_eq!(chain.node_error(run, "b"), text);
    assert_eq!(chain.position(), position);
    assert_eq!(chain.rows("PRAGMA user_version"), version);
}

/// KR-REQ-25.16: a decided refusal at a reservation gives the run exactly one paused settlement.
///
/// The engine meets a ceiling at the second node. The node and the run are paused, the chain is
/// exhausted and one item of the limit is raised, and the outbox holds one event that says the run
/// paused. It passes before the reservation and the pause share a transaction, so it is a control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decided_refusal_gives_one_paused_settlement() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "b")
            .expect("the refusal is recorded")
            .contains("causal limit exhausted"),
    );
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert!(chain.budget().exhausted);
    assert_eq!(chain.causal_limit_rows(), 1);
    assert_eq!(chain.paused_settlements(run), 1);
}

/// KR-REQ-25.16: a storage error while a reservation records its refusal still pauses the node.
///
/// The journal refuses to record the item of the limit, so the reservation fails with a storage
/// error that is not a decided refusal. The engine pauses the node with that error's text, the
/// reservation leaves the budget as it was and no item of the limit exists. It passes at the base,
/// so it is a control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reservation_storage_error_still_pauses_the_node_when_the_pause_write_succeeds() {
    let chain = paused_chain(&Plan {
        setup: "CREATE TRIGGER planted_limit_failure BEFORE INSERT ON outbox_events \
                WHEN NEW.event_type = 'attention.causal_limit' \
                BEGIN SELECT RAISE(ABORT, 'planted limit failure'); END;",
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.node(run, "a"), NodeStatus::Success);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert!(
        chain
            .node_error(run, "b")
            .expect("the error is recorded")
            .contains("planted limit failure"),
        "the storage error names the planted trigger"
    );
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert!(
        !chain.budget().exhausted,
        "the reservation rolled back with its record"
    );
    assert_eq!(chain.causal_limit_rows(), 0);
}

/// KR-REQ-25.17: a rearm does not resume a run paused at a review node or for a stale generation.
///
/// One run paused for a review that waits on a predecessor that did not settle, and one whose
/// pause carries the stale-generation text. No budget lifts either. Both stay as they were, with
/// no event for either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_does_not_resume_runs_paused_at_a_review_node_or_for_a_stale_generation() {
    let chain = paused_chain(&Plan {
        actions_left: None,
        plant: vec![(0, review_pause)],
        ..two_notices()
    })
    .await;
    let review = chain.run_id;
    let stale_text = format!(
        "stale causal generation 0 rejected against budget generation 0 for root {}",
        chain.root
    );
    let stale = chain.plant_run(
        1,
        chain.target.workflow_id,
        chain.target.revision.get(),
        WorkflowRunStatus::Paused,
        0,
        &[
            ("a", NodeStatus::Paused, Some(&stale_text)),
            ("b", NodeStatus::Pending, None),
        ],
    );
    assert!(chain.budget().exhausted);
    let review_text = chain.node_error(review, "a");

    let position = chain.position();
    chain.rearm(1_300);
    for run in [review, stale] {
        assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
        assert_eq!(chain.generation(run), 0);
        assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
        assert_eq!(chain.events_of_run_after(position, run), 0);
    }
    assert_eq!(chain.node_error(review, "a"), review_text);
    assert_eq!(chain.node_error(stale, "a"), Some(stale_text));
    assert!(chain.start_all(1_400).is_empty());
}

/// KR-REQ-25.17: a rearm does not resume a run paused because its grant was refused.
///
/// The engine pauses the node with the authority's own refusal text when the grant it reads
/// before a dispatch is revoked. No budget lifts that, so the run, its node and its text stay as
/// they were, and no event names the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_does_not_resume_a_run_paused_for_a_refused_grant() {
    let chain = paused_chain(&Plan {
        actions_left: None,
        plant: vec![(0, grant_refusal)],
        ..two_notices()
    })
    .await;
    let run = chain.run_id;
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    let text = chain.node_error(run, "a").expect("the refusal is recorded");
    assert!(text.contains("has been revoked"), "{text}");
    assert!(!text.contains("causal limit exhausted"), "{text}");
    assert!(chain.budget().exhausted);

    let position = chain.position();
    chain.rearm(1_300);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.generation(run), 0);
    assert_eq!(chain.node(run, "a"), NodeStatus::Paused);
    assert_eq!(chain.node_error(run, "a"), Some(text));
    assert_eq!(chain.events_of_run_after(position, run), 0);
    assert!(chain.start_all(1_400).is_empty());
}

/// KR-REQ-25.17: the text of every refusal of a chain's budget is the text the rearm recognises.
///
/// The five reasons the budget refuses a node with come from the budget itself, and each one
/// matches for its own chain. The stale-generation text, the text of a paused workflow, a review
/// pause and another chain's refusal do not.
#[test]
fn every_refusal_of_the_chains_budget_is_recognised_by_its_text() {
    let root = CausalRootId::new(Uuid::from_bytes([7; 16]));
    let other = CausalRootId::new(Uuid::from_bytes([8; 16]));
    let fresh = || CausalBudget::new(root, 0, kr_automation::Inherited::DEFAULTS);
    let mut sessions = fresh();
    sessions.max_sessions = 0;
    let mut exhausted = fresh();
    exhausted.exhaust();
    let reasons = [
        action_refusal(root),
        spend_refusal(root),
        sessions
            .reserve_session(1_000)
            .expect_err("a session the chain does not allow")
            .to_string(),
        lifetime_refusal(root),
        exhausted
            .reserve_action(0, 1_000)
            .expect_err("a chain that already ran out")
            .to_string(),
    ];
    for text in &reasons {
        assert!(kr_automation::error::is_chain_refusal(text, root), "{text}");
        assert!(
            !kr_automation::error::is_chain_refusal(text, other),
            "another chain's refusal is not this chain's: {text}"
        );
    }
    for text in [
        format!("stale causal generation 0 rejected against budget generation 1 for root {root}"),
        format!("workflow {} is paused", workflow_id(21)),
        review_pause(root),
        grant_refusal(root),
    ] {
        assert!(
            !kr_automation::error::is_chain_refusal(&text, root),
            "{text}"
        );
    }
}

/// KR-REQ-25.16: a refused reservation and the pause it owes are written in one transaction.
///
/// A trigger in the journal aborts the update that pauses the node. With the reservation and the
/// pause in one write, that failure takes the reservation back: the budget is not exhausted, no
/// item of the limit exists and the run and node stay running. Without the trigger, the refusal
/// leaves the chain exhausted together with the node and the run paused, and a rearm resumes the
/// run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_reservation_pauses_the_run_in_the_same_commit() {
    let chain = paused_chain(&two_notices()).await;
    let run = chain.run_id;
    // The run is made to look as it does while its second node is claimed and not yet
    // reserved for, with the chain open and at the end of its allowance.
    chain
        .connection()
        .execute_batch(&format!(
            "UPDATE workflow_runs SET status = 'running', ended_at_ms = NULL WHERE run_id = '{run}'; \
             UPDATE node_receipts SET status = 'running', error_json = NULL, ended_at_ms = NULL \
             WHERE run_id = '{run}' AND node_id = 'b';"
        ))
        .expect("the run is mid-dispatch");
    let mut budget = chain.budget();
    budget.exhausted = false;
    budget.paused = false;
    budget.attention_emitted = false;
    budget.total_actions = budget.max_actions;
    chain.service.store().save_budget(&budget).unwrap();
    let limits = chain.causal_limit_rows();
    let settlements = chain.paused_settlements(run);
    chain
        .connection()
        .execute_batch(
            "CREATE TRIGGER planted_pause_failure BEFORE UPDATE OF status ON node_receipts \
             WHEN NEW.status = 'paused' \
             BEGIN SELECT RAISE(ABORT, 'planted pause failure'); END;",
        )
        .expect("the trigger is planted");

    let error = chain
        .service
        .store()
        .reserve_node_budget(run, "b", chain.root, false, 0, 1_400)
        .expect_err("the pause fails inside the reservation");
    assert!(
        error.to_string().contains("planted pause failure"),
        "{error:?}"
    );
    let after = chain.budget();
    assert!(!after.exhausted, "the reservation was taken back");
    assert_eq!(after.total_actions, budget.total_actions);
    assert_eq!(chain.causal_limit_rows(), limits);
    assert_eq!(chain.status(run), WorkflowRunStatus::Running);
    assert_eq!(chain.node(run, "b"), NodeStatus::Running);

    chain
        .connection()
        .execute_batch("DROP TRIGGER planted_pause_failure;")
        .expect("the trigger is removed");
    let refusal = chain
        .service
        .store()
        .reserve_node_budget(run, "b", chain.root, false, 0, 1_450)
        .expect_err("the allowance is out");
    assert!(refusal.is_decided(), "{refusal:?}");
    assert!(chain.budget().exhausted);
    assert_eq!(chain.causal_limit_rows(), limits + 1);
    assert_eq!(chain.status(run), WorkflowRunStatus::Paused);
    assert_eq!(chain.node(run, "b"), NodeStatus::Paused);
    assert_eq!(chain.paused_settlements(run), settlements + 1);
    chain.rearm(1_500);
    assert_eq!(chain.status(run), WorkflowRunStatus::Pending);
}
