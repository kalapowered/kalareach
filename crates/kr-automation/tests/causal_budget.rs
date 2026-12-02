//! Causal budgets: the ceilings, exhaustion, rearm, and the chain that spans two workflows.
//!
//! The central case is this: two workflows that are each individually acyclic trigger one
//! another slowly, across controller restarts, and exhaust one persistent budget rather than
//! escaping through per-run limits that reset with every run.
//!
//! Every chain here is built the only way one can be: a run started through `workflow.run` is an
//! external trigger with a root the host mints, and every descendant is started by the host's own
//! trigger dispatcher from the journal's record of the node that produced its trigger. No test
//! names a parent, because nothing a caller sends can.

use std::sync::Arc;

use kr_attention::store::{Claimant, Liveness};
use kr_attention::time::BootMark;
use kr_attention::{Attention, HostReading};
use kr_automation::{
    AttentionSubject, AutomationError, AutomationService, CausalBudget, ManualClock,
    MockActionRunner, Submitted, TriggerDecision, WorkflowStore, create_workflow_definition,
};
use kr_protocol::attention::{AttentionRule, AttentionSource};
use kr_protocol::automation::{
    DEFAULT_CAUSAL_DEPTH_LIMIT, DEFAULT_CAUSAL_SESSIONS_LIMIT, WorkflowActionKind,
    WorkflowDefinition, WorkflowEnableParams, WorkflowInstallParams, WorkflowRunParams,
    WorkflowRunStatus,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{CausalRootId, GrantId, WorkflowId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, Uuid};

mod common;

use common::Submit;

fn test_root_id(v: u8) -> CausalRootId {
    CausalRootId::new(Uuid::from_bytes([v; 16]))
}

fn test_wf_id(v: u8) -> WorkflowId {
    WorkflowId::new(Uuid::from_bytes([v; 16]))
}

fn test_grant_id(v: u8) -> GrantId {
    GrantId::new(Uuid::from_bytes([v; 16]))
}

/// The grants these definitions name, as the host holds them.
///
/// A definition names a grant and the host reads it from its own store, so every suite that runs
/// one puts that grant in first. What a narrower or withdrawn grant does is its own suite's
/// subject.
/// Grant 1 carries every right; grant 2 carries only the change-set right, and no management.
fn authority() -> std::sync::Arc<kr_automation::GrantTable> {
    let table = common::every_right(&[test_grant_id(1)]);
    table.insert(common::grant_of(
        test_grant_id(2),
        &[kr_protocol::rights::ActionRight::ChangesetCreate],
    ));
    table
}

/// A one-node workflow triggered by `trigger`, whose node's success produces the event its action
/// kind fixes, and which may take another turn inside a chain it already appears in.
fn recurring_workflow(
    id: u8,
    name: &str,
    trigger: &str,
    action_kind: WorkflowActionKind,
) -> WorkflowDefinition {
    let node = common::node("step", action_kind);
    let mut def = create_workflow_definition(
        test_wf_id(id),
        1,
        name,
        test_grant_id(1),
        vec![node],
        vec![],
    );
    def.trigger.event_type = trigger.to_owned();
    def.explicit_recurrence = true;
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

fn open(journal: &std::path::Path, clock: &Arc<ManualClock>) -> AutomationService {
    AutomationService::open(
        journal,
        common::host(
            Arc::new(MockActionRunner::new()),
            authority(),
            Arc::clone(clock) as Arc<dyn kr_automation::HostClock>,
        ),
    )
    .expect("the journal opens")
}

fn in_memory() -> AutomationService {
    AutomationService::in_memory(common::host(
        Arc::new(MockActionRunner::new()),
        authority(),
        Arc::new(ManualClock::new(1_000)),
    ))
    .expect("a service")
}

/// The one decision a dispatch pass took, for a pass that matched one workflow.
fn only(mut decisions: Vec<TriggerDecision>) -> TriggerDecision {
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    decisions.remove(0)
}

fn code(error: &AutomationError) -> ErrorCode {
    ProtocolError::from(error).code
}

fn reading(now_ms: u64) -> HostReading {
    HostReading::new(BootMark::of(b"causal-budget-test"), now_ms, now_ms, true)
}

/// What the host says when it cannot tell whether the last owner is still running.
const UNKNOWN: &dyn Fn(&ProcessStartIdentity) -> Liveness = &|_| Liveness::Unknown;

/// A durable attention state on disk, opened as this process.
fn attention_at(path: &std::path::Path, now_ms: u64) -> Attention {
    Attention::open(
        path,
        reading(now_ms),
        &Claimant::new(
            ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
            UNKNOWN,
        ),
    )
    .expect("the attention state opens")
}

/// KR-ACC-032. Two workflows trigger one another across restarts and share one budget.
///
/// KR-REQ-25.16: one causal budget spans every workflow in the chain and survives a restart;
/// exhaustion at the default depth of 16 pauses the chain with `CAUSAL_LIMIT`, admits no further
/// descendant and raises one attention item.
///
/// Each definition is a single node with no edges, so neither is cyclic on its own and neither
/// can breach a per-run ceiling. The first finishes by producing the event the second is triggered
/// by, and the second the event that triggers the first. The chain they form between them is what
/// the budget counts. Every step runs in a fresh process against the same journal, which is what a
/// controller restart leaves behind: the budget, the pending trigger and the dispatcher's own
/// position are all read back from the journal.
#[tokio::test]
async fn mutually_triggering_workflows_exhaust_one_persistent_budget() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let copy = recurring_workflow(
        1,
        "copy",
        "review.completed",
        WorkflowActionKind::MaterializeChangeset,
    );
    let review = recurring_workflow(
        2,
        "review",
        "changeset.materialized",
        WorkflowActionKind::RequestReview,
    );

    // The first trigger is external, so the host mints the root.
    let root = {
        let service = open(journal.path(), &clock);
        install_and_enable(&service, &copy, 1_000);
        install_and_enable(&service, &review, 1_000);
        let first = service
            .submit_run(&run_params(&copy, "external-1"), 1_000)
            .await
            .expect("the external trigger runs");
        assert_eq!(first.depth.get(), 1);
        first.causal_root_id
    };

    // Each further step is a fresh process against the same journal, a minute later.
    let mut runs = 1_u64;
    let refusal = loop {
        let service = open(journal.path(), &clock);
        assert!(
            service
                .recover(clock_now(&clock))
                .expect("recovery")
                .is_empty(),
            "every run so far finished before its process stopped"
        );
        let now_ms = 1_000 + runs * 60_000;
        clock.set(now_ms);

        let decision = only(
            service
                .dispatch_triggers(now_ms)
                .await
                .expect("the dispatcher runs"),
        );
        match decision.outcome {
            Ok(run_id) => {
                runs += 1;
                let expected = if runs.is_multiple_of(2) {
                    &review
                } else {
                    &copy
                };
                assert_eq!(decision.workflow_id, expected.workflow_id);
                let run = service
                    .store()
                    .run_summary(run_id)
                    .expect("the journal")
                    .expect("the run");
                assert_eq!(
                    run.causal_root_id, root,
                    "every descendant stays under the root the host minted"
                );
                assert_eq!(run.depth.get(), runs);
                assert_eq!(run.status, WorkflowRunStatus::Completed);
                assert!(runs < 100, "the chain should have been stopped by now");
            }
            Err(error) => break error,
        }
    };

    assert_eq!(
        runs, DEFAULT_CAUSAL_DEPTH_LIMIT,
        "the chain ran to the depth ceiling and no further"
    );
    assert_eq!(code(&refusal), ErrorCode::CausalLimit, "{refusal}");

    // The pause survives the restart that follows it, and nothing else gets in.
    let service = open(journal.path(), &clock);
    let budget = service
        .store()
        .get_budget(root)
        .expect("the budget reads")
        .expect("the budget outlived the restart");
    assert!(budget.exhausted);
    assert!(budget.paused);
    assert!(
        service
            .dispatch_triggers(2_000_000)
            .await
            .expect("the dispatcher runs")
            .is_empty(),
        "an exhausted chain produced nothing further to trigger"
    );

    // Exactly one attention item, however many refusals the chain collected.
    let inbox = journal.path().join("attention.state");
    {
        let mut attention = attention_at(&inbox, 2_000_000);
        let raised = service
            .deliver_attention(
                &mut attention,
                AttentionSource::Semantic,
                reading(2_000_000),
                2_000_000,
            )
            .expect("the attention records deliver");
        assert_eq!(raised, 1, "an exhausted chain raises exactly one item");
        let engine = attention.engine().expect("the engine");
        assert_eq!(engine.items().count(), 1);
        assert_eq!(
            engine.items().next().expect("the item").rule,
            AttentionRule::AdapterFailed
        );
    }

    // The item is in the attention state, not in a process. Both come back after a restart,
    // and the acknowledged record is not delivered a second time.
    let after_restart = open(journal.path(), &clock);
    let mut attention = attention_at(&inbox, 2_100_000);
    assert_eq!(
        attention.engine().expect("the engine").items().count(),
        1,
        "the item outlived the process that raised it"
    );
    assert_eq!(
        after_restart
            .deliver_attention(
                &mut attention,
                AttentionSource::Semantic,
                reading(2_100_000),
                2_100_000,
            )
            .expect("nothing is owed"),
        0
    );
    assert_eq!(attention.engine().expect("the engine").items().count(), 1);
}

/// The journal's positions are not dense: a run's events sit between two attention records. The
/// attention consumer reads past them, and the attention state is told so, so it records no
/// history gap and marks nothing uncertain, whether the records arrive in one delivery or two.
#[tokio::test]
async fn run_events_between_attention_records_leave_no_history_gap() {
    let service = in_memory();
    let def = recurring_workflow(9, "one-shot", "tests.passed", WorkflowActionKind::RunTests);
    install_and_enable(&service, &def, 1_000);
    let journal = tempfile::tempdir().expect("a directory for the attention state");
    let mut attention = attention_at(&journal.path().join("attention.state"), 1_000);

    // A run commits its events, then its chain runs out of time and owes an attention record.
    let first = service
        .submit_run(&run_params(&def, "evt-first"), 1_000)
        .await
        .expect("the run completes");
    assert!(
        service
            .store()
            .reserve_budget_action(first.causal_root_id, 0, 0, 1_000 + 3_600_001)
            .is_err(),
        "the chain is out of lifetime"
    );
    let first_alert = service.store().pending_attention().expect("the journal")[0].sequence;
    assert!(first_alert > 1, "the run's own events came first");
    assert_eq!(
        service
            .deliver_attention(
                &mut attention,
                AttentionSource::Semantic,
                reading(3_700_000),
                3_700_000,
            )
            .expect("delivers"),
        1
    );

    // Another run's events, then another chain's record.
    let second = service
        .submit_run(&run_params(&def, "evt-second"), 3_700_000)
        .await
        .expect("the run completes");
    assert!(
        service
            .store()
            .reserve_budget_action(second.causal_root_id, 0, 0, 3_700_000 + 3_600_001)
            .is_err(),
        "the chain is out of lifetime"
    );
    let second_alert = service.store().pending_attention().expect("the journal")[0].sequence;
    assert!(
        second_alert > first_alert + 1,
        "a run's events sit between them"
    );
    assert_eq!(
        service
            .deliver_attention(
                &mut attention,
                AttentionSource::Semantic,
                reading(7_400_000),
                7_400_000,
            )
            .expect("delivers"),
        1
    );

    assert!(
        attention.gaps().expect("the gaps").is_empty(),
        "{:?}",
        attention.gaps()
    );
    let engine = attention.engine().expect("the engine");
    assert_eq!(engine.items().count(), 2);
    assert!(engine.items().all(|item| !item.uncertain));
    assert_eq!(
        engine.consumed(kr_attention::Origin::Environment, AttentionSource::Semantic),
        Some(second_alert),
        "the state stands at the last record this consumer read"
    );
}

fn clock_now(clock: &ManualClock) -> u64 {
    kr_automation::HostClock::now_ms(clock)
}

/// KR-REQ-25.15: a workflow does not retrigger on its own descendants unless the reviewed
/// definition says so. A definition document that says nothing of recurrence, as a client sends one
/// to `workflow.install`, reads as recurrence off, is refused another turn in its own chain, and
/// nothing further runs; the same workflow with explicit recurrence takes it. The node creates a
/// session, which every platform accepts in a definition; a node that runs a command is refused on
/// Windows.
#[tokio::test]
async fn self_retrigger_is_refused_without_explicit_recurrence() {
    let service = in_memory();
    let mut written = create_workflow_definition(
        test_wf_id(3),
        1,
        "self-trigger",
        test_grant_id(1),
        vec![common::node("step", WorkflowActionKind::CreateSession)],
        vec![],
    );
    written.trigger.event_type = "session.created".to_owned();
    // The document as it travels, with the field a client leaves out left out.
    let mut document = serde_json::to_value(&written).expect("a document");
    document
        .as_object_mut()
        .expect("a document is an object")
        .remove("explicit_recurrence")
        .expect("the builder wrote the field");
    let def: WorkflowDefinition = serde_json::from_value(document).expect("the document reads");
    assert!(
        !def.explicit_recurrence,
        "recurrence is off until a definition asks for it"
    );
    install_and_enable(&service, &def, 1_000);

    service
        .submit_run(&run_params(&def, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");

    let decision = only(service.dispatch_triggers(2_000).await.expect("a pass"));
    let error = decision
        .outcome
        .expect_err("the workflow cannot retrigger on its own descendant");
    assert!(error.to_string().contains("retrigger"), "{error}");
    assert_eq!(
        service
            .store()
            .list_runs(Some(def.workflow_id))
            .expect("the journal")
            .len(),
        1,
        "nothing further ran under the chain"
    );

    // The control: the same workflow with explicit recurrence takes another turn in its own chain.
    let recurring_service = in_memory();
    let recurring = recurring_workflow(
        3,
        "self-trigger",
        "session.created",
        WorkflowActionKind::CreateSession,
    );
    install_and_enable(&recurring_service, &recurring, 1_000);
    recurring_service
        .submit_run(&run_params(&recurring, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");
    only(
        recurring_service
            .dispatch_triggers(2_000)
            .await
            .expect("a pass"),
    )
    .outcome
    .expect("explicit recurrence takes another turn");
}

/// KR-REQ-25.15: a descendant's root, depth and parent are the journal's record of the node that
/// produced its trigger, and its trigger's identifier is that node's action identifier. The nodes
/// create sessions, which every platform accepts in a definition.
#[tokio::test]
async fn a_descendant_takes_its_ancestry_from_the_node_that_produced_its_trigger() {
    let service = in_memory();
    let first = recurring_workflow(4, "first", "manual", WorkflowActionKind::CreateSession);
    let second = recurring_workflow(
        5,
        "second",
        "session.created",
        WorkflowActionKind::CreateSession,
    );
    install_and_enable(&service, &first, 1_000);
    install_and_enable(&service, &second, 1_000);

    let root_run = service
        .submit_run(&run_params(&first, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");

    let decisions = service.dispatch_triggers(2_000).await.expect("a pass");
    let descendant = decisions
        .iter()
        .find(|decision| decision.workflow_id == second.workflow_id)
        .expect("the second workflow was triggered");
    let run_id = *descendant.outcome.as_ref().expect("the descendant started");
    let run = service
        .store()
        .run_summary(run_id)
        .expect("the journal")
        .expect("the run");

    let producing = service
        .store()
        .list_node_receipts(root_run.run_id)
        .expect("the journal");
    assert_eq!(run.causal_root_id, root_run.causal_root_id);
    assert_eq!(run.depth.get(), 2);
    assert_eq!(run.parent_run_id.0, Some(root_run.run_id));
    assert_eq!(run.parent_node_id.0.as_deref(), Some("step"));
    assert_eq!(
        run.trigger_event_id,
        format!(
            "{}{}",
            kr_automation::DERIVED_TRIGGER_PREFIX,
            producing[0].action_id
        ),
        "the trigger is named by the producing node's action identifier"
    );

    // The same event again is the same trigger: another pass starts nothing.
    assert!(
        service
            .dispatch_triggers(3_000)
            .await
            .expect("a pass")
            .iter()
            .all(|decision| decision.workflow_id != second.workflow_id
                || decision.event_sequence != descendant.event_sequence),
        "an event the dispatcher has passed is not decided again"
    );
}

/// KR-REQ-25.16: a chain creates at most its default ten sessions.
///
/// A node that creates a session spends the chain's session allowance.
#[tokio::test]
async fn created_sessions_are_reserved_against_the_chain() {
    sessions_are_reserved(
        6,
        "session-maker",
        "session.created",
        WorkflowActionKind::CreateSession,
    )
    .await;
}

/// KR-REQ-25.16: a node that runs a command runs it in a session of its own, so it spends the
/// chain's session allowance as a node that creates one does.
#[tokio::test]
async fn a_command_node_spends_the_chains_session_allowance_too() {
    sessions_are_reserved(
        41,
        "command-maker",
        "command.completed",
        WorkflowActionKind::ShellCommand,
    )
    .await;
}

/// KR-REQ-25.16: a review node asks for a session of its own, so its one action charges one
/// session to its chain, and the chain's default ten are the whole allowance for reviews as for
/// every other node that creates a session.
#[tokio::test]
async fn a_review_node_charges_one_session_to_its_chain() {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);
    let def = recurring_workflow(
        44,
        "reviewer",
        "review.completed",
        WorkflowActionKind::RequestReview,
    );
    if cfg!(windows) {
        // No review node is offered on Windows, so there is no session to charge: the install is
        // refused as the kind, and nothing of the chain's allowance is in question.
        let refusal = service
            .submit_install(
                &WorkflowInstallParams {
                    workflow_id: def.workflow_id,
                    revision: def.revision,
                    definition: def.clone(),
                    grant_reference: def.grant_reference,
                },
                1_000,
            )
            .expect_err("Windows offers no review node");
        assert!(
            matches!(
                refusal,
                AutomationError::ActionUnavailable {
                    action_kind: WorkflowActionKind::RequestReview
                }
            ),
            "{refusal}"
        );
        return;
    }
    install_and_enable(&service, &def, 1_000);

    let first = service
        .submit_run(&run_params(&def, "review-0"), 1_000)
        .await
        .expect("the review's run is admitted");
    let budget = service
        .store()
        .get_budget(first.causal_root_id)
        .unwrap()
        .expect("a budget exists");
    assert_eq!(budget.total_actions, 1, "one node, one action");
    assert_eq!(
        budget.created_sessions, 1,
        "the reviewer's session is charged to the chain that asked for it"
    );

    sessions_are_reserved(
        45,
        "reviewer-chain",
        "review.completed",
        WorkflowActionKind::RequestReview,
    )
    .await;
}

async fn sessions_are_reserved(number: u8, name: &str, event: &str, kind: WorkflowActionKind) {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);

    let def = recurring_workflow(number, name, event, kind);
    install_and_enable(&service, &def, 1_000);

    let first = service
        .submit_run(&run_params(&def, "session-0"), 1_000)
        .await
        .expect("the first session-creating run is admitted");
    let root = first.causal_root_id;

    // Ten sessions are the whole allowance.
    for step in 1..DEFAULT_CAUSAL_SESSIONS_LIMIT {
        let decision = only(service.dispatch_triggers(1_000).await.expect("a pass"));
        decision
            .outcome
            .unwrap_or_else(|error| panic!("session {step} should be admitted: {error}"));
    }
    let budget = service
        .store()
        .get_budget(root)
        .unwrap()
        .expect("a budget exists");
    assert_eq!(budget.created_sessions, DEFAULT_CAUSAL_SESSIONS_LIMIT);

    // The eleventh run is admitted, and its node is refused the session it would create.
    let decision = only(service.dispatch_triggers(1_000).await.expect("a pass"));
    let eleventh = decision.outcome.expect("the run itself fits the chain");
    let run = service
        .store()
        .run_summary(eleventh)
        .unwrap()
        .expect("the run");
    assert_eq!(run.status, WorkflowRunStatus::Paused);
    let budget = service.store().get_budget(root).unwrap().unwrap();
    assert!(budget.exhausted, "the eleventh session exhausted the chain");
}

/// KR-REQ-25.16: a chain lives for its default hour and no longer.
///
/// A chain that has run out of time starts nothing further.
#[tokio::test]
async fn an_expired_lifetime_stops_further_descendants() {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);

    let def = recurring_workflow(
        7,
        "long-chain",
        "tests.passed",
        WorkflowActionKind::RunTests,
    );
    install_and_enable(&service, &def, 1_000);
    service
        .submit_run(&run_params(&def, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");

    // An hour and a second after the root was created, the chain is out of lifetime.
    let expired = 1_000 + 3_600_001;
    clock.set(expired);
    let error = only(service.dispatch_triggers(expired).await.expect("a pass"))
        .outcome
        .expect_err("an expired chain admits nothing further");
    assert!(error.to_string().contains("lifetime"), "{error}");
}

/// KR-REQ-25.17: only a rearm under a grant this host holds with the management right starts a new
/// budget; a late descendant of the old one cannot spend it.
///
/// An authorised rearm gives the chain a fresh budget; a late descendant does not get it.
#[tokio::test]
async fn rearm_is_authorised_and_refuses_late_descendants() {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);

    let def = recurring_workflow(8, "rearmed", "tests.passed", WorkflowActionKind::RunTests);
    install_and_enable(&service, &def, 1_000);

    // The first run finishes, and the trigger its node produced waits for the dispatcher.
    let first = service
        .submit_run(&run_params(&def, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");
    let root = first.causal_root_id;

    // Exhaust the chain by hand, as a breached ceiling would.
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.exhaust();
    service.store().save_budget(&budget).unwrap();

    // Under a grant without the management right nothing changes, and neither does it under a
    // grant this host does not hold.
    let refused = service
        .submit_rearm(root, test_grant_id(2), 0, 2_000)
        .expect_err("no right");
    assert!(
        refused.to_string().contains("automation.manage"),
        "{refused}"
    );
    service
        .submit_rearm(root, test_grant_id(9), 0, 2_000)
        .expect_err("no such grant");
    assert!(service.store().get_budget(root).unwrap().unwrap().exhausted);

    let continued = service
        .submit_rearm(root, test_grant_id(1), 0, 2_000)
        .expect("an authorised rearm");
    assert!(
        continued.started.is_empty(),
        "a chain exhausted by hand refused no descendant to continue from"
    );
    assert_eq!(continued.result.generation.get(), 1);
    let rearmed = service.store().get_budget(root).unwrap().unwrap();
    assert!(!rearmed.exhausted);
    assert_eq!(rearmed.generation, 1);
    assert_eq!(
        rearmed.total_runs, 0,
        "the counters were reset with the flags"
    );
    assert_eq!(
        rearmed.max_runs,
        CausalBudget::new(root, 0, kr_automation::Inherited::DEFAULTS).max_runs,
        "nobody had to raise a ceiling to make the chain usable again"
    );

    // The trigger from before the rearm belongs to the old generation.
    let late = only(service.dispatch_triggers(3_000).await.expect("a pass"))
        .outcome
        .expect_err("a late descendant cannot spend the new budget");
    assert!(
        late.to_string().contains("stale causal generation"),
        "{late}"
    );

    // A fresh external trigger is a root of its own.
    let fresh = service
        .submit_run(&run_params(&def, "evt-fresh"), 3_000)
        .await
        .expect("a fresh root runs");
    assert_ne!(fresh.causal_root_id, root);
}

/// A workflow whose node raises no event, under grant 1: its runs add admissions of the grant and
/// trigger nothing.
fn filler_workflow(id: u8) -> WorkflowDefinition {
    create_workflow_definition(
        test_wf_id(id),
        1,
        "filler",
        test_grant_id(1),
        vec![common::node("notice", WorkflowActionKind::AttentionNotice)],
        vec![],
    )
}

/// Installs the recurring workflow and a filler, and runs the recurring workflow once from outside,
/// so that its root run is done and the trigger its node produced waits for the dispatcher.
async fn a_chain_beside_a_filler(
    service: &AutomationService,
) -> (WorkflowDefinition, WorkflowDefinition, CausalRootId) {
    let def = recurring_workflow(8, "rearmed", "tests.passed", WorkflowActionKind::RunTests);
    let filler = filler_workflow(9);
    install_and_enable(service, &def, 1_000);
    install_and_enable(service, &filler, 1_000);
    let first = service
        .submit_run(&run_params(&def, "evt-1"), 1_000)
        .await
        .expect("the first run is admitted");
    (def, filler, first.causal_root_id)
}

/// Fills grant 1's minute window with runs of `filler`, from `from_ms` on, until the grant holds its
/// whole allowance of admissions in it. The chain's root run is one of them, so one fewer is added.
///
/// A further external run of `filler` is then refused by the rate, which pauses `filler` and no
/// other workflow.
async fn fill_the_grants_window(
    service: &AutomationService,
    filler: &WorkflowDefinition,
    from_ms: u64,
) {
    let allowance = kr_automation::admission::DEFAULT_GRANT_MAX_ADMISSIONS_PER_MINUTE;
    for index in 0..allowance - 1 {
        service
            .submit_run(
                &run_params(filler, &format!("fill-{index}")),
                from_ms + index,
            )
            .await
            .unwrap_or_else(|error| panic!("filling run {index} is admitted: {error}"));
    }
    let over = service
        .submit_run(&run_params(filler, "fill-over"), from_ms + allowance)
        .await
        .expect_err("a run past the grant's rate is refused");
    assert!(
        over.to_string().contains("rate limit"),
        "the grant's window is full: {over}"
    );
}

/// How many attention items name any revision of `workflow_id`.
fn items_naming(service: &AutomationService, workflow_id: WorkflowId) -> usize {
    service
        .store()
        .pending_attention()
        .expect("the outbox")
        .iter()
        .filter(|record| {
            matches!(
                &record.subject,
                AttentionSubject::Workflow { workflow_id: named, .. } if *named == workflow_id
            )
        })
        .count()
}

/// A late descendant of a rearmed chain is refused as late before the rates are read.
///
/// With the grant's minute window full, a descendant from the generation a rearm left is answered
/// with the stale-generation refusal and not with the rate's. It is a trigger no budget would have
/// spent, so the workflow it was to start is not paused and no attention item names it.
#[tokio::test]
async fn a_late_descendant_of_a_rearmed_chain_is_refused_as_late_when_its_grants_rate_window_is_full()
 {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);
    let (def, filler, root) = a_chain_beside_a_filler(&service).await;

    // Exhaust the chain by hand and rearm it, so the root run's trigger is from the old generation.
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.exhaust();
    service.store().save_budget(&budget).unwrap();
    service
        .submit_rearm(root, test_grant_id(1), 0, 2_000)
        .expect("an authorised rearm");

    fill_the_grants_window(&service, &filler, 2_000).await;

    let late = only(service.dispatch_triggers(3_000).await.expect("a pass"))
        .outcome
        .expect_err("a late descendant is refused");
    assert!(
        late.to_string().contains("stale causal generation"),
        "the refusal is the generation's: {late}"
    );
    assert_eq!(
        code(&late),
        ErrorCode::CausalLimit,
        "the refusal is a causal limit: {late}"
    );
    assert!(
        !late.to_string().contains("rate limit"),
        "the rate was not read: {late}"
    );
    assert!(
        matches!(
            service
                .store()
                .is_paused(def.workflow_id, def.revision.get()),
            Ok(false)
        ),
        "the late trigger paused nothing"
    );
    assert_eq!(
        items_naming(&service, def.workflow_id),
        0,
        "the late trigger raised no attention item for its workflow"
    );
}

/// A descendant of the chain's current generation still meets the rates.
///
/// The same full window and the same pass as the late descendant's, with no rearm: the descendant
/// belongs to the generation the chain stands on, so the generation check lets it through and the
/// grant's rate refuses it, pausing its workflow and raising the one item that pause owes.
#[tokio::test]
async fn a_current_descendant_is_still_refused_by_the_rate_limit_when_its_grants_rate_window_is_full()
 {
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = open(journal.path(), &clock);
    let (def, filler, _root) = a_chain_beside_a_filler(&service).await;

    fill_the_grants_window(&service, &filler, 2_000).await;

    let refused = only(service.dispatch_triggers(3_000).await.expect("a pass"))
        .outcome
        .expect_err("the grant's rate refuses the descendant");
    assert!(
        refused.to_string().contains("rate limit"),
        "the refusal is the rate's: {refused}"
    );
    assert!(
        matches!(
            service
                .store()
                .is_paused(def.workflow_id, def.revision.get()),
            Ok(true)
        ),
        "the breach paused the workflow"
    );
    assert_eq!(
        items_naming(&service, def.workflow_id),
        1,
        "the pause owes one attention item"
    );
}

/// KR-REQ-25.16: a reservation and the exhaustion it causes are one atomic step, and an exhausted
/// chain owes one attention item however many reservations it refused.
///
/// Concurrent dispatches cannot both take the last free action of a chain.
#[test]
fn concurrent_action_reservations_do_not_oversubscribe() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let store = Arc::new(WorkflowStore::open(journal.path()).expect("the journal opens"));
    let root = test_root_id(10);

    let mut budget = CausalBudget::new(root, 1_000, kr_automation::Inherited::DEFAULTS);
    budget.max_actions = 20;
    store.save_budget(&budget).expect("the budget saves");

    let threads: Vec<_> = (0..8)
        .map(|_| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                (0..10)
                    .filter(|_| store.reserve_budget_action(root, 0, 0, 1_000).is_ok())
                    .count()
            })
        })
        .collect();

    let granted: usize = threads
        .into_iter()
        .map(|t| t.join().expect("a thread"))
        .sum();
    assert_eq!(granted, 20, "no more than the ceiling was ever granted");

    let final_budget = store.get_budget(root).unwrap().unwrap();
    assert_eq!(final_budget.total_actions, 20);
    assert!(final_budget.exhausted);

    // However many threads were refused, the chain owes one attention item.
    let pending = store.pending_attention().expect("the outbox reads");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].subject, AttentionSubject::CausalRoot(root));
}

/// KR-REQ-25.16: each of the chain's ceilings, depth, runs, actions and lifetime, pauses and
/// exhausts the chain when it is passed, and an exhausted chain refuses everything after.
///
/// The budget itself, not a run, is what the ceilings live on.
#[test]
fn budget_enforces_each_default_ceiling() {
    let mut budget = CausalBudget::new(test_root_id(1), 1_000, kr_automation::Inherited::DEFAULTS);
    budget.max_depth = 3;
    budget.reserve_run(1, 1_000).unwrap();
    budget.reserve_run(2, 1_010).unwrap();
    budget.reserve_run(3, 1_020).unwrap();
    let err = budget.reserve_run(4, 1_030).unwrap_err();
    assert!(err.to_string().contains("depth"));
    assert!(budget.exhausted && budget.paused);
    assert!(
        budget
            .reserve_run(1, 1_040)
            .unwrap_err()
            .to_string()
            .contains("exhausted"),
        "an exhausted chain refuses even a run it would otherwise have room for"
    );

    let mut budget = CausalBudget::new(test_root_id(2), 1_000, kr_automation::Inherited::DEFAULTS);
    budget.max_actions = 3;
    for at in [1_001, 1_002, 1_003] {
        budget.reserve_action(0, at).unwrap();
    }
    assert!(
        budget
            .reserve_action(0, 1_004)
            .unwrap_err()
            .to_string()
            .contains("actions")
    );
    let summary = budget.to_summary(1_005);
    assert!(summary.exhausted);
    assert_eq!(summary.total_actions.get(), 3);

    let mut budget = CausalBudget::new(test_root_id(3), 1_000, kr_automation::Inherited::DEFAULTS);
    budget.max_runs = 2;
    budget.reserve_run(1, 1_001).unwrap();
    budget.reserve_run(2, 1_002).unwrap();
    assert!(
        budget
            .reserve_run(2, 1_003)
            .unwrap_err()
            .to_string()
            .contains("runs")
    );

    let mut budget = CausalBudget::new(test_root_id(4), 1_000, kr_automation::Inherited::DEFAULTS);
    budget.max_lifetime_ms = 5_000;
    budget.reserve_run(1, 2_000).unwrap();
    assert!(
        budget
            .reserve_run(1, 7_001)
            .unwrap_err()
            .to_string()
            .contains("lifetime")
    );
}

/// KR-REQ-25.16: a chain's reservations survive a restart.
///
/// A budget is the journal's, not a process's: it comes back as it was left.
#[test]
fn budget_persists_across_store_reopen() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let root = test_root_id(6);

    {
        let store = WorkflowStore::open(journal.path()).unwrap();
        // A chain's budget is written with its root; a reservation reaches no chain that has none.
        assert!(store.reserve_budget_action(root, 0, 0, 1_000).is_err());
        store
            .save_budget(&CausalBudget::new(
                root,
                1_000,
                kr_automation::Inherited::DEFAULTS,
            ))
            .unwrap();
        store.reserve_budget_action(root, 0, 0, 1_010).unwrap();
        store.reserve_budget_action(root, 0, 0, 1_020).unwrap();
    }

    {
        let store = WorkflowStore::open(journal.path()).unwrap();
        let budget = store.get_budget(root).unwrap().expect("a budget exists");
        assert_eq!(budget.total_actions, 2);
        assert!(!budget.exhausted);
    }
}

/// KR-REQ-25.18: a callback whose causality is not authenticated starts a chain of its own at depth
/// one, under its own budget, and cannot join or spend another; a replay of it runs once.
///
/// An unauthenticated external callback starts a new chain under host-wide limits.
#[tokio::test]
async fn an_external_callback_is_a_new_external_trigger() {
    let service = in_memory();
    let def = recurring_workflow(
        9,
        "callback",
        "callback.received",
        WorkflowActionKind::RunTests,
    );
    install_and_enable(&service, &def, 1_000);

    let first = service
        .submit_run(&run_params(&def, "callback-1"), 1_000)
        .await
        .expect("the callback runs");
    let second = service
        .submit_run(&run_params(&def, "callback-2"), 1_000)
        .await
        .expect("a second callback runs");

    assert_ne!(
        first.causal_root_id, second.causal_root_id,
        "each external trigger is its own root, so one cannot spend another's budget"
    );
    assert_eq!(first.depth.get(), 1);
    assert_eq!(second.depth.get(), 1);

    // A repeat of the same event identifier is the same trigger, and runs once.
    let repeat = service
        .submit_run(&run_params(&def, "callback-1"), 1_000)
        .await
        .expect_err("a replayed callback is deduplicated");
    assert!(repeat.to_string().contains("duplicate trigger"), "{repeat}");
}

/// A runner whose node named `slow` waits for a permit the test hands out, and whose every other
/// node succeeds at once.
struct Selective {
    permits: Arc<tokio::sync::Semaphore>,
    entered: Arc<std::sync::atomic::AtomicUsize>,
}

impl kr_automation::ActionRunner for Selective {
    fn cancel(&self, _dispatch: &kr_automation::Dispatch<'_>) -> kr_automation::Cancellation {
        kr_automation::Cancellation::Unsupported
    }

    fn execute(
        &self,
        dispatch: &kr_automation::Dispatch<'_>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = kr_automation::Result<kr_automation::ActionOutcome>>
                + Send,
        >,
    > {
        let kind = dispatch.node.action_kind;
        let gated = dispatch.node.node_id == "slow";
        let permits = Arc::clone(&self.permits);
        let entered = Arc::clone(&self.entered);
        Box::pin(async move {
            if gated {
                entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                permits
                    .acquire()
                    .await
                    .expect("the gate stays open")
                    .forget();
            }
            Ok(kr_automation::ActionOutcome::Success {
                output: kr_automation::stand_in_output(kind),
            })
        })
    }
}

/// A one-node workflow triggered by `trigger`, with the node named `node_id`.
fn one_step(
    id: u8,
    name: &str,
    trigger: &str,
    node_id: &str,
    kind: WorkflowActionKind,
) -> WorkflowDefinition {
    let mut def = create_workflow_definition(
        test_wf_id(id),
        1,
        name,
        test_grant_id(1),
        vec![common::node(node_id, kind)],
        vec![],
    );
    def.trigger.event_type = trigger.to_owned();
    def
}

/// KR-REQ-25.17: a rearm under a grant without the management right changes nothing; an
/// authorised one continues the chain once, and a run that is executing moves with the chain.
///
/// An authorised rearm continues the chain it rearms: the descendant the exhausted budget refused
/// runs once, in the same chain and the new generation, and spends the new budget. A run that is
/// executing when the rearm comes moves to the new generation, so what its node triggers after
/// the rearm is admitted against the new budget, and a second rearm has nothing left to continue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_continues_its_chain_once_and_a_running_run_moves_with_it() {
    let runner = Arc::new(Selective {
        permits: Arc::new(tokio::sync::Semaphore::new(0)),
        entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let clock = Arc::new(ManualClock::new(1_000));
    let journal = tempfile::tempdir().expect("a journal directory");
    let service = Arc::new(
        AutomationService::open(
            journal.path(),
            common::host(
                Arc::clone(&runner) as Arc<dyn kr_automation::ActionRunner>,
                authority(),
                Arc::clone(&clock) as Arc<dyn kr_automation::HostClock>,
            ),
        )
        .expect("the journal opens"),
    );
    // The producer's success triggers a slow workflow and a quick one. The quick one's success
    // triggers the workflow the exhausted chain refuses; the slow one's triggers a late one.
    let producer = one_step(20, "producer", "manual", "p", WorkflowActionKind::RunTests);
    let slow = one_step(
        21,
        "slow",
        "tests.passed",
        "slow",
        WorkflowActionKind::RequestReview,
    );
    let quick = one_step(
        22,
        "quick",
        "tests.passed",
        "q",
        WorkflowActionKind::MaterializeChangeset,
    );
    let refused = one_step(
        23,
        "refused",
        "changeset.materialized",
        "d",
        WorkflowActionKind::AttentionNotice,
    );
    let late = one_step(
        24,
        "late",
        "review.completed",
        "e",
        WorkflowActionKind::AttentionNotice,
    );
    for def in [&producer, &slow, &quick, &refused, &late] {
        install_and_enable(&service, def, 1_000);
    }

    let root = service
        .submit_run(&run_params(&producer, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    // Two more runs fit the chain: the slow one and the quick one.
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.total_runs = budget.max_runs - 2;
    service.store().save_budget(&budget).unwrap();
    let admitted = service.admit_triggers(1_100);
    assert!(admitted.stopped.is_none(), "{:?}", admitted.stopped);
    assert_eq!(admitted.started.len(), 2, "{:?}", admitted.decisions);
    let mut executing = None;
    for run in admitted.started {
        let record = service
            .store()
            .get_run_record(run.run_id())
            .unwrap()
            .expect("recorded");
        if record.workflow_id == slow.workflow_id {
            let service = Arc::clone(&service);
            executing = Some(tokio::spawn(async move { service.execute(run).await }));
        } else {
            let ran = service.execute(run).await.expect("the quick run answers");
            assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
        }
    }
    let executing = executing.expect("the slow run started");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while runner.entered.load(std::sync::atomic::Ordering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the slow action began"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    // The quick run's success triggers a third descendant, which the full chain refuses.
    let exhausted = only(service.admit_triggers(1_150).decisions);
    assert_eq!(exhausted.workflow_id, refused.workflow_id);
    assert_eq!(
        code(exhausted.outcome.as_ref().expect_err("refused")),
        ErrorCode::CausalLimit
    );

    // Under a grant without the management right, nothing is rearmed or continued.
    service
        .submit_rearm(root, test_grant_id(2), 0, 1_200)
        .expect_err("no right");
    assert!(service.store().get_budget(root).unwrap().unwrap().exhausted);

    let continued = service
        .submit_rearm(root, test_grant_id(1), 0, 1_300)
        .expect("an authorised rearm");
    assert_eq!(
        continued.started.len(),
        1,
        "the refused descendant is continued"
    );
    let continuation = continued.started.into_iter().next().expect("one run");
    let record = service
        .store()
        .get_run_record(continuation.run_id())
        .unwrap()
        .expect("recorded");
    assert_eq!(record.workflow_id, refused.workflow_id);
    assert_eq!(record.causal_root_id, root, "the same chain");
    assert_eq!(record.generation, 1, "the new generation");
    assert_eq!(
        record.depth, 3,
        "where the refused descendant would have stood"
    );
    let ran = service
        .execute(continuation)
        .await
        .expect("the continuation runs");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    let rearmed = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!(rearmed.generation, 1);
    assert_eq!(
        rearmed.total_runs, 1,
        "the continuation spent the new budget"
    );
    assert!(!rearmed.exhausted);

    // The slow run was executing when the rearm came, so it moved to the new generation. What
    // its success triggers after the rearm belongs to the new budget and spends it.
    runner.permits.add_permits(1);
    let slow_ran = executing
        .await
        .expect("the task ends")
        .expect("the slow run answers");
    assert_eq!(slow_ran.status, WorkflowRunStatus::Completed);
    let moved = only(service.dispatch_triggers(1_500).await.expect("a pass"));
    assert_eq!(moved.workflow_id, late.workflow_id);
    let admitted = moved
        .outcome
        .expect("a descendant of the moved run is admitted in the new generation");
    assert_eq!(
        service
            .store()
            .get_run_record(admitted)
            .unwrap()
            .expect("recorded")
            .generation,
        1
    );

    // The continuation was spent: the same request again is told the chain went on, starts
    // nothing, and leaves the new budget as the two runs of the new generation spent it.
    let again = service
        .submit_rearm(root, test_grant_id(1), 0, 1_600)
        .expect("the same request is answered");
    assert!(again.started.is_empty());
    assert_eq!(again.result.generation.get(), 1);
    let kept = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!(kept.generation, 1);
    assert_eq!(kept.total_runs, 2, "no second budget");
}

/// KR-REQ-25.17: an authorised rearm is what gives a chain its depth ceiling stopped a new budget.
///
/// A chain its depth ceiling stopped is continued by a rearm, and goes as deep again: the ceiling
/// counts the depth the new generation adds past where the previous one stopped, so the
/// continuation one level past the ceiling is admitted rather than refused by the ceiling again.
#[tokio::test]
async fn a_rearm_continues_a_chain_its_depth_ceiling_stopped() {
    let service = in_memory();
    let copy = recurring_workflow(
        1,
        "copy",
        "review.completed",
        WorkflowActionKind::MaterializeChangeset,
    );
    let review = recurring_workflow(
        2,
        "review",
        "changeset.materialized",
        WorkflowActionKind::RequestReview,
    );
    install_and_enable(&service, &copy, 1_000);
    install_and_enable(&service, &review, 1_000);
    let root = service
        .submit_run(&run_params(&copy, "external-1"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;

    // Runs until the chain is refused, and answers the deepest run it reached.
    let deepest = |service: &AutomationService| {
        service
            .store()
            .list_runs(None)
            .expect("the journal")
            .iter()
            .filter(|run| run.causal_root_id == root)
            .map(|run| run.depth.get())
            .max()
            .expect("the chain has runs")
    };
    let refused = loop {
        let decision = only(service.dispatch_triggers(2_000).await.expect("a pass"));
        if let Err(error) = decision.outcome {
            break error;
        }
    };
    assert_eq!(code(&refused), ErrorCode::CausalLimit, "{refused}");
    assert_eq!(deepest(&service), DEFAULT_CAUSAL_DEPTH_LIMIT);

    let continued = service
        .submit_rearm(root, test_grant_id(1), 0, 3_000)
        .expect("an authorised rearm");
    assert_eq!(
        continued.started.len(),
        1,
        "the descendant the ceiling refused"
    );
    let ran = service
        .execute(continued.started.into_iter().next().expect("one run"))
        .await
        .expect("the continuation runs");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(ran.depth.get(), DEFAULT_CAUSAL_DEPTH_LIMIT + 1);

    let refused = loop {
        let decision = only(service.dispatch_triggers(4_000).await.expect("a pass"));
        if let Err(error) = decision.outcome {
            break error;
        }
    };
    assert_eq!(code(&refused), ErrorCode::CausalLimit, "{refused}");
    assert_eq!(
        deepest(&service),
        2 * DEFAULT_CAUSAL_DEPTH_LIMIT,
        "the new generation added as much depth again"
    );
    let budget = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!(budget.generation, 1);
    assert_eq!(budget.base_depth, DEFAULT_CAUSAL_DEPTH_LIMIT);
    assert!(budget.exhausted);
}

/// KR-REQ-25.17: a rearm continues a refused descendant at most once, so a second rearm cannot
/// spend it again.
///
/// A continuation the new generation's budget refuses is spent with the rest: the rearm's
/// transaction leaves the chain holding no continuation, so a later rearm has nothing to spend a
/// second time.
#[test]
fn a_continuation_the_new_budget_refuses_is_spent() {
    use kr_automation::{CausalContext, CausalParent, Inherited, Placement};
    let journal = tempfile::tempdir().expect("a journal directory");
    let store = WorkflowStore::open(journal.path()).expect("the journal opens");
    let def = recurring_workflow(5, "deep", "tests.passed", WorkflowActionKind::RunTests);
    store.save_definition(&def, 1_000).unwrap();
    let root_context = CausalContext::new_root();
    let root = root_context.root_id;
    let root_run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x51; 16]));
    store
        .commit_trigger_and_run(root_run, &def, "evt-root", &root_context, 1_000)
        .expect("the root is admitted");
    // A descendant past the depth ceiling: refused, and kept for a rearm.
    let past = |generation: u64, depth: u64| CausalContext {
        root_id: root,
        generation,
        depth,
        parent: Some(CausalParent {
            run_id: root_run,
            node_id: "step".to_owned(),
        }),
    };
    store
        .commit_trigger_and_run(
            kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x52; 16])),
            &def,
            "evt-deep",
            &past(0, DEFAULT_CAUSAL_DEPTH_LIMIT + 1),
            1_100,
        )
        .expect_err("past the ceiling");

    // The rearm hands the continuation over once, and the new budget refuses it too.
    let mut handed = 0;
    store
        .guarded(&common::admitted, |journal| {
            journal.rearm_budget(root, 0, 1_200, |journal, continuation, generation| {
                handed += 1;
                journal
                    .commit_trigger_and_run(
                        kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x53; 16])),
                        &def,
                        &continuation.event_id,
                        &past(generation, 1_000),
                        1_200,
                        Placement::Start,
                        Inherited::DEFAULTS,
                    )
                    .expect_err("the new budget refuses it as well");
                Ok(None::<()>)
            })
        })
        .expect("the rearm");
    assert_eq!(handed, 1);

    let mut handed_again = 0;
    store
        .guarded(&common::admitted, |journal| {
            journal.rearm_budget(root, 1, 1_300, |_, _, _| {
                handed_again += 1;
                Ok(None::<()>)
            })
        })
        .expect("a second rearm");
    assert_eq!(handed_again, 0, "the continuation was spent");
}

/// A chain whose first run has finished, with its budget run out as a breached ceiling would
/// leave it, and the chain's root.
async fn an_exhausted_chain(service: &AutomationService, number: u8) -> CausalRootId {
    let def = recurring_workflow(
        number,
        "exhausted",
        "tests.passed",
        WorkflowActionKind::RunTests,
    );
    install_and_enable(service, &def, 1_000);
    let root = service
        .submit_run(&run_params(&def, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    run_out(service, root);
    root
}

/// Runs the chain's budget out, as a breached ceiling does.
fn run_out(service: &AutomationService, root: CausalRootId) {
    let mut budget = service.store().get_budget(root).unwrap().unwrap();
    budget.exhaust();
    service.store().save_budget(&budget).unwrap();
}

/// KR-REQ-25.17: a repeat of a rearm gives no second budget, even when the chain has run out
/// again since the first copy of the request was answered.
///
/// The request names the generation it leaves. The first copy moves the chain from it to the next;
/// a copy sent again, because the reply was lost, finds the chain past it and is answered with
/// where the chain is, whatever state the new budget is in. A request that leaves the generation
/// the chain is on rearms it again, which is the control: the repeat is told apart by the
/// generation and not by the chain being in good standing.
#[tokio::test]
async fn a_repeat_of_a_rearm_gives_no_second_budget() {
    let service = in_memory();
    let root = an_exhausted_chain(&service, 60).await;

    let first = service
        .submit_rearm(root, test_grant_id(1), 0, 2_000)
        .expect("an authorised rearm");
    assert_eq!(first.result.generation.get(), 1);
    assert!(!service.store().get_budget(root).unwrap().unwrap().exhausted);

    // The chain runs out again before the copy of the request that was not answered arrives.
    run_out(&service, root);
    let repeat = service
        .submit_rearm(root, test_grant_id(1), 0, 3_000)
        .expect("the repeat is answered");
    assert_eq!(repeat.result.generation.get(), 1, "told where the chain is");
    assert!(repeat.started.is_empty());
    let kept = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!(kept.generation, 1);
    assert!(kept.exhausted, "the repeat gave the chain nothing");
    assert_eq!(kept.rearmed_at_ms, Some(2_000), "and touched nothing");

    // A generation the chain is not on and has not left is refused as a conflict.
    let wrong = service
        .submit_rearm(root, test_grant_id(1), 5, 3_500)
        .expect_err("the chain is not on generation 5");
    assert_eq!(code(&wrong), ErrorCode::DraftConflict, "{wrong}");

    // The control: a request that leaves the generation the chain is on rearms it.
    let second = service
        .submit_rearm(root, test_grant_id(1), 1, 4_000)
        .expect("the chain is on generation 1 and has run out");
    assert_eq!(second.result.generation.get(), 2);
    assert!(!service.store().get_budget(root).unwrap().unwrap().exhausted);
}

/// KR-REQ-25.17: the repeat of a rearm that was performed is recognised by a read that changes
/// nothing, for a caller that may rearm the chain and for nobody else. A paired device rearms a
/// chain that acts under the grant it holds.
#[tokio::test]
async fn the_repeat_of_a_rearm_is_recognised_by_a_read_that_changes_nothing() {
    // Grant 1 is the owner's workflow grant, and grant 3 is a device's, with management rights.
    let table = common::every_right(&[test_grant_id(1), test_grant_id(3)]);
    let service = AutomationService::in_memory(common::host(
        Arc::new(MockActionRunner::new()),
        table,
        Arc::new(ManualClock::new(1_000)),
    ))
    .expect("a service");
    let root = an_exhausted_chain(&service, 62).await;
    let params = |grant: GrantId, leaves: u64| kr_protocol::automation::WorkflowRearmParams {
        causal_root_id: root,
        grant_reference: grant,
        generation: kr_protocol::scalars::U64::new(leaves),
    };

    // Before the rearm there is nothing to recognise.
    assert!(
        service
            .rearmed(&params(test_grant_id(1), 0), None, 2_000)
            .expect("the read")
            .is_none()
    );

    // The control: a device rearms a chain that acts under the grant it holds.
    let own = service
        .rearm(
            &params(test_grant_id(1), 0),
            &Submitted {
                answered: None,
                key: &common::fresh_action(Method::WorkflowRearm),
                admission: &common::admitted,
                caller_grant: Some(test_grant_id(1)),
            },
            2_000,
        )
        .expect("a device rearms its own grant's chain");
    assert_eq!(own.result.generation.get(), 1);
    let before = service.store().get_budget(root).unwrap().unwrap();

    let repeat = |grant: GrantId, leaves: u64, caller: Option<GrantId>| {
        service.rearmed(&params(grant, leaves), caller, 3_000)
    };
    // The owner and the device that rearmed it are told where the chain is.
    for caller in [None, Some(test_grant_id(1))] {
        let told = repeat(test_grant_id(1), 0, caller)
            .expect("the read")
            .expect("the repeat is recognised");
        assert_eq!(told, own.result);
    }
    // A request leaving any other generation is not a repeat.
    assert!(repeat(test_grant_id(1), 1, None).expect("read").is_none());
    assert!(repeat(test_grant_id(1), 5, None).expect("read").is_none());
    // A device under a grant the chain does not act under is told nothing of it, and one that names
    // a grant it does not hold is refused.
    assert!(
        repeat(test_grant_id(3), 0, Some(test_grant_id(3)))
            .expect("the read")
            .is_none()
    );
    let borrowed = repeat(test_grant_id(1), 0, Some(test_grant_id(3)))
        .expect_err("a device names the grant it holds");
    assert_eq!(code(&borrowed), ErrorCode::PermissionDenied, "{borrowed}");
    // A grant that may not rearm is told nothing.
    let unheld = repeat(test_grant_id(9), 0, None).expect_err("a grant the host does not hold");
    assert_eq!(code(&unheld), ErrorCode::PermissionDenied, "{unheld}");

    assert_eq!(
        service.store().get_budget(root).unwrap().unwrap(),
        before,
        "none of the reads changed the chain"
    );
}

/// KR-REQ-25.17: the runs a rearm continues are in the journal when it commits, so a daemon that
/// stops before it has started them finds them and runs them when it starts again.
#[tokio::test]
async fn a_rearm_whose_runs_were_not_started_before_a_restart_continues_after_it() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let copy = recurring_workflow(
        1,
        "copy",
        "review.completed",
        WorkflowActionKind::MaterializeChangeset,
    );
    let review = recurring_workflow(
        2,
        "review",
        "changeset.materialized",
        WorkflowActionKind::RequestReview,
    );
    let root = {
        let service = open(journal.path(), &clock);
        install_and_enable(&service, &copy, 1_000);
        install_and_enable(&service, &review, 1_000);
        let root = service
            .submit_run(&run_params(&copy, "external-1"), 1_000)
            .await
            .expect("the root runs")
            .causal_root_id;
        let refused = loop {
            let decision = only(service.dispatch_triggers(2_000).await.expect("a pass"));
            if let Err(error) = decision.outcome {
                break error;
            }
        };
        assert_eq!(code(&refused), ErrorCode::CausalLimit, "{refused}");

        // The rearm commits, and the process stops before it has started what it continued.
        let continued = service
            .submit_rearm(root, test_grant_id(1), 0, 3_000)
            .expect("an authorised rearm");
        assert_eq!(continued.started.len(), 1);
        root
    };

    let service = open(journal.path(), &clock);
    let mut resumed = service.recover(4_000).expect("recovery");
    assert_eq!(resumed.len(), 1, "the continued run is taken up");
    let ran = service
        .execute(resumed.remove(0))
        .await
        .expect("the continued run executes");
    assert_eq!(ran.status, WorkflowRunStatus::Completed, "{ran:?}");
    assert_eq!(ran.causal_root_id, root);
    assert_eq!(ran.depth.get(), DEFAULT_CAUSAL_DEPTH_LIMIT + 1);
    let budget = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!(budget.generation, 1);
}

/// KR-REQ-25.17: an admission that no longer stands writes nothing, because it is asked before the
/// rearm's first write.
#[tokio::test]
async fn a_rearm_whose_admission_has_lapsed_writes_nothing() {
    let service = in_memory();
    let root = an_exhausted_chain(&service, 63).await;
    let lapsed = || {
        Err(AutomationError::Lapsed {
            code: ErrorCode::PermissionDenied,
            detail: "the authority this request was admitted under was withdrawn".to_owned(),
        })
    };
    let params = kr_protocol::automation::WorkflowRearmParams {
        causal_root_id: root,
        grant_reference: test_grant_id(1),
        generation: kr_protocol::scalars::U64::new(0),
    };

    let key = common::fresh_action(Method::WorkflowRearm);
    let refused = service
        .rearm(
            &params,
            &Submitted {
                answered: None,
                key: &key,
                admission: &lapsed,
                caller_grant: None,
            },
            2_000,
        )
        .expect_err("the admission lapsed");
    assert_eq!(code(&refused), ErrorCode::PermissionDenied, "{refused}");
    let kept = service.store().get_budget(root).unwrap().unwrap();
    assert_eq!((kept.generation, kept.exhausted), (0, true));

    // The control: the same request under an admission that stands rearms the chain.
    service
        .rearm(
            &params,
            &Submitted {
                answered: None,
                key: &key,
                admission: &common::admitted,
                caller_grant: None,
            },
            2_000,
        )
        .expect("the admission stands");
    assert_eq!(
        service
            .store()
            .get_budget(root)
            .unwrap()
            .unwrap()
            .generation,
        1
    );
}

/// KR-REQ-09.09: a rearm refused for what the chain's budget holds (a root nothing is known for,
/// a chain on another generation, a budget that has not run out) says nothing of that budget to a
/// request whose admission has lapsed: the admission is asked first, and its refusal is the answer.
/// Under an admission that stands the same requests meet the same refusals as before. The repeat of
/// a rearm that was performed is answered from the chain without the admission, which it has
/// nothing left to use, and a device is still told of no chain but its own grant's.
#[tokio::test]
async fn a_rearm_refused_for_its_chains_state_waits_for_its_admission() {
    let table = common::every_right(&[test_grant_id(1), test_grant_id(3)]);
    let service = AutomationService::in_memory(common::host(
        Arc::new(MockActionRunner::new()),
        table,
        Arc::new(ManualClock::new(1_000)),
    ))
    .expect("a service");
    let root = an_exhausted_chain(&service, 65).await;
    let lapsed = || {
        Err(AutomationError::Lapsed {
            code: ErrorCode::PermissionDenied,
            detail: "the authority this request was admitted under was withdrawn".to_owned(),
        })
    };
    let rearm = |chain: CausalRootId,
                 leaves: u64,
                 admission: &(dyn Fn() -> kr_automation::Result<()> + Send + Sync),
                 caller_grant: Option<GrantId>| {
        service.rearm(
            &kr_protocol::automation::WorkflowRearmParams {
                causal_root_id: chain,
                grant_reference: caller_grant.unwrap_or_else(|| test_grant_id(1)),
                generation: kr_protocol::scalars::U64::new(leaves),
            },
            &Submitted {
                answered: None,
                key: &common::fresh_action(Method::WorkflowRearm),
                admission,
                caller_grant,
            },
            2_000,
        )
    };
    let refusal = |result: kr_automation::Result<kr_automation::Rearmed>| {
        let error = result.expect_err("the rearm is refused");
        (code(&error), error.to_string())
    };

    // A chain on another generation, and a root nothing is known for.
    let (word, _) = refusal(rearm(root, 5, &lapsed, None));
    assert_eq!(word, ErrorCode::PermissionDenied, "another generation");
    let (word, _) = refusal(rearm(test_root_id(9), 0, &lapsed, None));
    assert_eq!(word, ErrorCode::PermissionDenied, "an unknown root");
    // The control: the admission stands, and the state is what refuses.
    let (word, _) = refusal(rearm(root, 5, &common::admitted, None));
    assert_eq!(word, ErrorCode::DraftConflict, "another generation");
    let (word, detail) = refusal(rearm(test_root_id(9), 0, &common::admitted, None));
    assert_eq!(word, ErrorCode::InvalidArgument, "{detail}");
    assert!(detail.contains("causal root not found"), "{detail}");

    // A budget that has not run out: the chain is rearmed once and is in good standing.
    rearm(root, 0, &common::admitted, None).expect("the first rearm");
    let (word, _) = refusal(rearm(root, 1, &lapsed, None));
    assert_eq!(word, ErrorCode::PermissionDenied, "a budget that stands");
    let (word, detail) = refusal(rearm(root, 1, &common::admitted, None));
    assert_eq!(word, ErrorCode::InvalidArgument, "{detail}");
    assert!(detail.contains("has not run out"), "{detail}");

    // The repeat of the rearm that was performed is answered under a lapsed admission, as it
    // would be after the window, and a device is told no more of the chain than before.
    let repeated = rearm(root, 0, &lapsed, None).expect("the repeat is answered from the chain");
    assert_eq!(repeated.result.generation.get(), 1);
    let (word, detail) = refusal(rearm(root, 0, &lapsed, Some(test_grant_id(3))));
    assert_eq!(word, ErrorCode::InvalidArgument, "{detail}");
    assert!(detail.contains("causal root not found"), "{detail}");
}

/// KR-REQ-25.17: a rearm that fails part way leaves the chain, the item and the version as they
/// were, the refused descendant still waiting for the rearm that will continue it.
///
/// The continuation that fails has been reached, so the record that ends the item and the raise
/// of the version were written before it. Neither survives the rollback.
#[test]
fn a_rearm_that_fails_part_way_leaves_the_chain_the_item_and_the_version_as_they_were() {
    use kr_automation::{CausalContext, CausalParent};
    let journal = tempfile::tempdir().expect("a journal directory");
    let store = WorkflowStore::open(journal.path()).expect("the journal opens");
    let def = recurring_workflow(64, "deep", "tests.passed", WorkflowActionKind::RunTests);
    store.save_definition(&def, 1_000).unwrap();
    let root_context = CausalContext::new_root();
    let root = root_context.root_id;
    let root_run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x61; 16]));
    store
        .commit_trigger_and_run(root_run, &def, "evt-root", &root_context, 1_000)
        .expect("the root is admitted");
    store
        .commit_trigger_and_run(
            kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x62; 16])),
            &def,
            "evt-deep",
            &CausalContext {
                root_id: root,
                generation: 0,
                depth: DEFAULT_CAUSAL_DEPTH_LIMIT + 1,
                parent: Some(CausalParent {
                    run_id: root_run,
                    node_id: "step".to_owned(),
                }),
            },
            1_100,
        )
        .expect_err("past the ceiling");

    // The grant store cannot be read when the continuation is admitted.
    let types = attention_types(journal.path());
    let version = version_in(journal.path());
    assert_eq!(types, ["attention.causal_limit"]);
    let mut reached = 0;
    let failed = store
        .guarded(&common::admitted, |journal| {
            journal.rearm_budget(root, 0, 1_200, |_, _, _| {
                reached += 1;
                Err::<Option<()>, _>(AutomationError::AuthorityUnavailable(
                    "the grant store is down".to_owned(),
                ))
            })
        })
        .expect_err("the rearm fails");
    assert!(matches!(failed, AutomationError::AuthorityUnavailable(_)));
    assert_eq!(reached, 1, "the continuation ran before it failed");
    assert_eq!(attention_types(journal.path()), types);
    assert_eq!(version_in(journal.path()), version);
    let kept = store.get_budget(root).unwrap().unwrap();
    assert_eq!((kept.generation, kept.exhausted), (0, true));

    // The continuation is still there for the rearm that succeeds.
    let mut handed = 0;
    store
        .guarded(&common::admitted, |journal| {
            journal.rearm_budget(root, 0, 1_300, |_, continuation, _| {
                handed += 1;
                assert_eq!(continuation.event_id, "evt-deep");
                Ok(None::<()>)
            })
        })
        .expect("the rearm");
    assert_eq!(handed, 1);
}

/// KR-REQ-25.16: a chain the host admits holds section 25's defaults: depth 16, 64 runs, 100
/// actions, ten created sessions and one hour. One root whose success triggers 64 workflows
/// admits 63 of them, which fill its 64 runs, and the next is refused with `CAUSAL_LIMIT`; a
/// second root spends its 100 actions, and the next is refused the same way.
#[tokio::test]
async fn a_new_chain_holds_the_default_ceilings() {
    let service = in_memory();
    let producer = one_step(30, "producer", "manual", "p", WorkflowActionKind::RunTests);
    install_and_enable(&service, &producer, 1_000);
    // Each consumer raises a notice, which produces no event, so nothing goes deeper than them.
    for index in 0..64_u8 {
        let consumer = one_step(
            100 + index,
            "consumer",
            "tests.passed",
            "n",
            WorkflowActionKind::AttentionNotice,
        );
        install_and_enable(&service, &consumer, 1_000);
    }

    let root = service
        .submit_run(&run_params(&producer, "evt-runs"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    let budget = service.store().get_budget(root).unwrap().expect("a budget");
    assert_eq!(
        (
            budget.max_depth,
            budget.max_runs,
            budget.max_actions,
            budget.max_sessions,
            budget.max_lifetime_ms,
        ),
        (16, 64, 100, 10, 3_600_000),
        "section 25's defaults"
    );
    assert_eq!(budget.total_runs, 1, "the root is the chain's first run");

    let decisions = service.dispatch_triggers(1_100).await.expect("a pass");
    assert_eq!(decisions.len(), 64, "every consumer was decided");
    assert_eq!(
        decisions
            .iter()
            .filter(|decision| decision.outcome.is_ok())
            .count(),
        63,
        "the root and 63 descendants fill the 64 runs"
    );
    for refused in decisions
        .iter()
        .filter_map(|decision| decision.outcome.as_ref().err())
    {
        assert_eq!(code(refused), ErrorCode::CausalLimit, "{refused}");
    }
    let budget = service.store().get_budget(root).unwrap().expect("a budget");
    assert_eq!(budget.total_runs, 64);
    assert!(budget.exhausted && budget.paused);

    // A second chain: its root's node took its first action, and it has 99 more.
    let second = service
        .submit_run(&run_params(&producer, "evt-actions"), 2_000)
        .await
        .expect("a second root runs")
        .causal_root_id;
    assert_eq!(
        service
            .store()
            .get_budget(second)
            .unwrap()
            .expect("a budget")
            .total_actions,
        1
    );
    for action in 2..=100 {
        service
            .store()
            .reserve_budget_action(second, 0, 0, 2_000)
            .unwrap_or_else(|error| panic!("action {action} fits the chain: {error}"));
    }
    let refused = service
        .store()
        .reserve_budget_action(second, 0, 0, 2_000)
        .expect_err("the 101st action is past the ceiling");
    assert_eq!(code(&refused), ErrorCode::CausalLimit, "{refused}");
    let budget = service
        .store()
        .get_budget(second)
        .unwrap()
        .expect("a budget");
    assert_eq!(budget.total_actions, 100);
    assert!(budget.exhausted && budget.paused);
}

/// A host whose managed allowance for new chains can change while chains run.
#[derive(Debug)]
struct Allowance(std::sync::atomic::AtomicU64);

impl kr_automation::HostCeilings for Allowance {
    fn sessions(&self) -> u64 {
        128
    }

    fn managed_spend(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// KR-REQ-25.16: a chain inherits the host's managed allowance when its root is admitted, and its
/// actions spend no more than that. The spend past it is refused with `CAUSAL_LIMIT` and pauses
/// the chain, whose next descendant is refused, with one attention item between them; a host that
/// raises its allowance afterwards widens only the chains that begin after the raise.
#[tokio::test]
async fn a_chain_spends_no_more_managed_allowance_than_it_inherited() {
    let allowance = Arc::new(Allowance(std::sync::atomic::AtomicU64::new(5)));
    let mut host = common::host(
        Arc::new(MockActionRunner::new()),
        authority(),
        Arc::new(ManualClock::new(1_000)),
    );
    host.ceilings = Arc::clone(&allowance) as Arc<dyn kr_automation::HostCeilings>;
    let service = AutomationService::in_memory(host).expect("a service");
    let producer = one_step(40, "producer", "manual", "p", WorkflowActionKind::RunTests);
    let consumer = one_step(
        41,
        "consumer",
        "tests.passed",
        "n",
        WorkflowActionKind::AttentionNotice,
    );
    install_and_enable(&service, &producer, 1_000);
    install_and_enable(&service, &consumer, 1_000);

    let root = service
        .submit_run(&run_params(&producer, "evt-narrow"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    let budget = |root| {
        service
            .store()
            .get_budget(root)
            .expect("the journal reads")
            .expect("the chain has a budget")
    };
    assert_eq!(budget(root).max_managed_spend, 5);

    // The host gives more from here on; the chain keeps what it inherited.
    allowance.0.store(50, std::sync::atomic::Ordering::SeqCst);
    service
        .store()
        .reserve_budget_action(root, 0, 3, 1_100)
        .expect("three of the five");
    service
        .store()
        .reserve_budget_action(root, 0, 2, 1_100)
        .expect("the last two");
    let refused = service
        .store()
        .reserve_budget_action(root, 0, 1, 1_100)
        .expect_err("past what the chain inherited");
    assert_eq!(code(&refused), ErrorCode::CausalLimit, "{refused}");
    assert_eq!(budget(root).managed_spend, 5);
    assert!(budget(root).exhausted && budget(root).paused);

    // The producer's success still waits to trigger the consumer, and the paused chain refuses it.
    let decision = only(service.dispatch_triggers(1_200).await.expect("a pass"));
    assert_eq!(decision.workflow_id, consumer.workflow_id);
    assert_eq!(
        code(decision.outcome.as_ref().expect_err("refused")),
        ErrorCode::CausalLimit
    );
    assert!(
        service
            .store()
            .list_runs(Some(consumer.workflow_id))
            .expect("the journal reads")
            .is_empty(),
        "the refused descendant never ran"
    );
    let owed = service
        .store()
        .pending_attention()
        .expect("the outbox reads")
        .into_iter()
        .filter(|record| record.subject == AttentionSubject::CausalRoot(root))
        .count();
    assert_eq!(owed, 1, "one item for the exhausted chain");

    // A chain that begins after the raise inherits the new allowance.
    let wider = service
        .submit_run(&run_params(&producer, "evt-wide"), 1_300)
        .await
        .expect("a new root runs")
        .causal_root_id;
    assert_eq!(budget(wider).max_managed_spend, 50);
}

/// KR-REQ-09.09: a rearm that finds the chain already past the generation it leaves, as the second
/// submission of one action identifier does, is answered from where the chain stands and says it
/// was answered from what an earlier submission left, so that the host holds it to the authority
/// check as it holds any recorded answer. A rearm that makes the chain's next generation answers
/// for itself.
#[tokio::test]
async fn a_rearm_that_finds_the_chain_already_rearmed_says_it_was_answered_from_a_record() {
    let table = common::every_right(&[test_grant_id(1)]);
    let service = AutomationService::in_memory(common::host(
        Arc::new(MockActionRunner::new()),
        table,
        Arc::new(ManualClock::new(1_000)),
    ))
    .expect("a service");
    let root = an_exhausted_chain(&service, 63).await;
    let params = kr_protocol::automation::WorkflowRearmParams {
        causal_root_id: root,
        grant_reference: test_grant_id(1),
        generation: kr_protocol::scalars::U64::new(0),
    };
    let key = common::fresh_action(Method::WorkflowRearm);
    let rearm = |answered: &std::sync::atomic::AtomicBool, now_ms: u64| {
        service.rearm(
            &params,
            &Submitted {
                answered: Some(answered),
                key: &key,
                admission: &common::admitted,
                caller_grant: None,
            },
            now_ms,
        )
    };

    let first = std::sync::atomic::AtomicBool::new(false);
    let rearmed = rearm(&first, 2_000).expect("the chain is rearmed");
    assert_eq!(rearmed.result.generation.get(), 1);
    assert!(
        !first.load(std::sync::atomic::Ordering::Acquire),
        "a rearm that is performed answers for itself"
    );

    let copy = std::sync::atomic::AtomicBool::new(false);
    let again = rearm(&copy, 3_000).expect("the chain already stands where the rearm leaves it");
    assert_eq!(again.result.generation.get(), 1);
    assert!(
        copy.load(std::sync::atomic::Ordering::Acquire),
        "a rearm that finds the chain rearmed says that it was answered from a record"
    );
}

/// The event types of the attention records the journal holds, oldest first.
fn attention_types(journal: &std::path::Path) -> Vec<String> {
    let connection =
        rusqlite::Connection::open(journal.join(kr_automation::store::WORKFLOW_DB_NAME))
            .expect("the journal opens");
    let mut statement = connection
        .prepare("SELECT event_type FROM outbox_events WHERE event_type LIKE 'attention.%' ORDER BY outbox_id")
        .expect("the statement");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("the rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("the types")
}

/// The schema version the journal at `journal` records.
fn version_in(journal: &std::path::Path) -> u32 {
    rusqlite::Connection::open(journal.join(kr_automation::store::WORKFLOW_DB_NAME))
        .expect("the journal opens")
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("the version")
}

/// A chain whose first run finished and whose lifetime ran out at a reservation, which leaves the
/// attention record a chain the host stops owes. `run_out` flips the budget and writes none.
async fn a_chain_that_ran_out(service: &AutomationService, number: u8) -> CausalRootId {
    let def = recurring_workflow(
        number,
        "exhausted",
        "tests.passed",
        WorkflowActionKind::RunTests,
    );
    install_and_enable(service, &def, 1_000);
    let root = service
        .submit_run(&run_params(&def, "evt-root"), 1_000)
        .await
        .expect("the root runs")
        .causal_root_id;
    service
        .store()
        .reserve_budget_action(root, 0, 0, 1_000 + 3_600_001)
        .expect_err("the chain is out of lifetime");
    root
}

/// The attention state takes what the journal owes it at `now_ms`, and says how many items it
/// raised.
fn deliver(service: &AutomationService, attention: &mut Attention, now_ms: u64) -> usize {
    service
        .deliver_attention(
            attention,
            AttentionSource::Semantic,
            reading(now_ms),
            now_ms,
        )
        .expect("the attention records deliver")
}

/// KR-REQ-25.17: an authorised rearm ends the item the exhausted chain raised.
///
/// The chain runs out at a reservation and the attention state raises its item, which has a
/// reminder due. The rearm writes the record that ends it: delivered, the item is gone, no
/// reminder is due even far past the time one would have been, and the same holds after both the
/// journal and the attention state are opened again.
#[tokio::test]
async fn a_rearm_ends_the_item_the_exhausted_chain_raised() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let service = open(journal.path(), &clock);
    let root = a_chain_that_ran_out(&service, 70).await;
    let inbox = journal.path().join("attention.state");
    let mut attention = attention_at(&inbox, 3_700_000);
    assert_eq!(deliver(&service, &mut attention, 3_700_000), 1);
    assert_eq!(attention.engine().expect("the engine").items().count(), 1);
    assert!(
        attention
            .next_deadline_of(&kr_attention::Origin::Environment, reading(3_700_000))
            .expect("the deadline reads")
            .is_some(),
        "an open item keeps a reminder"
    );

    service
        .submit_rearm(root, test_grant_id(1), 0, 3_800_000)
        .expect("an authorised rearm");
    deliver(&service, &mut attention, 3_800_000);
    assert_eq!(
        attention.engine().expect("the engine").items().count(),
        0,
        "the rearm ended the item"
    );
    let far = 3_800_000 + 86_400_000;
    assert_eq!(
        attention
            .next_deadline_of(&kr_attention::Origin::Environment, reading(far))
            .expect("the deadline reads"),
        None,
        "no reminder is due for an item that ended"
    );
    let outcomes = attention
        .tick(reading(far), &|_| Some(far))
        .expect("the attention state ticks");
    assert!(outcomes.is_empty(), "{outcomes:?}");

    drop(attention);
    drop(service);
    let service = open(journal.path(), &clock);
    let mut attention = attention_at(&inbox, far);
    assert_eq!(deliver(&service, &mut attention, far), 0);
    assert_eq!(
        attention.engine().expect("the engine").items().count(),
        0,
        "the item stays ended after a restart"
    );
}

/// KR-REQ-25.17: a chain that runs out again after a rearm raises a new item.
///
/// The second exhaustion is a new condition, so it enters the inbox as a raise with its count
/// reset, not as one more occurrence of the first item.
#[tokio::test]
async fn a_chain_that_runs_out_again_after_a_rearm_raises_a_new_item() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let service = open(journal.path(), &clock);
    let root = a_chain_that_ran_out(&service, 71).await;
    let mut attention = attention_at(&journal.path().join("attention.state"), 3_700_000);
    assert_eq!(deliver(&service, &mut attention, 3_700_000), 1);

    service
        .submit_rearm(root, test_grant_id(1), 0, 3_800_000)
        .expect("an authorised rearm");
    service
        .store()
        .reserve_budget_action(root, 1, 0, 3_800_000 + 3_600_001)
        .expect_err("the new budget runs out too");
    let raised = deliver(&service, &mut attention, 7_500_000);
    assert_eq!(raised, 1, "the second exhaustion is a raise of its own");
    let engine = attention.engine().expect("the engine");
    let items = engine.items().collect::<Vec<_>>();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].occurrences, 1, "the count started again");
}

/// KR-REQ-25.17: a continuation that runs the new budget out leaves the item open.
///
/// The rearm's own record that ends the old item comes before the continuation's refusal, so the
/// refusal raises the new one: the stream reads limit, ending, limit, and through the attention
/// state the chain ends with one open item that was raised twice.
#[tokio::test]
async fn a_continuation_that_runs_the_new_budget_out_leaves_the_item_open() {
    use kr_automation::{CausalContext, CausalParent, Inherited, Placement};
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let service = open(journal.path(), &clock);
    let store = service.store();
    let def = recurring_workflow(72, "deep", "tests.passed", WorkflowActionKind::RunTests);
    store.save_definition(&def, 1_000).unwrap();
    let root_context = CausalContext::new_root();
    let root = root_context.root_id;
    let root_run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x71; 16]));
    store
        .commit_trigger_and_run(root_run, &def, "evt-root", &root_context, 1_000)
        .expect("the root is admitted");
    let past = |generation: u64, depth: u64| CausalContext {
        root_id: root,
        generation,
        depth,
        parent: Some(CausalParent {
            run_id: root_run,
            node_id: "step".to_owned(),
        }),
    };
    store
        .commit_trigger_and_run(
            kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x72; 16])),
            &def,
            "evt-deep",
            &past(0, DEFAULT_CAUSAL_DEPTH_LIMIT + 1),
            1_100,
        )
        .expect_err("past the ceiling");
    let mut attention = attention_at(&journal.path().join("attention.state"), 1_200);
    assert_eq!(deliver(&service, &mut attention, 1_200), 1);

    store
        .guarded(&common::admitted, |journal| {
            journal.rearm_budget(root, 0, 1_300, |journal, continuation, generation| {
                journal
                    .commit_trigger_and_run(
                        kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x73; 16])),
                        &def,
                        &continuation.event_id,
                        &past(generation, 1_000),
                        1_300,
                        Placement::Start,
                        Inherited::DEFAULTS,
                    )
                    .expect_err("the new budget refuses it as well");
                Ok(None::<()>)
            })
        })
        .expect("the rearm");

    assert_eq!(
        attention_types(journal.path()),
        [
            "attention.causal_limit",
            "attention.causal_rearmed",
            "attention.causal_limit"
        ],
        "the ending comes between the two refusals"
    );
    assert_eq!(
        deliver(&service, &mut attention, 1_400),
        1,
        "the second refusal is a raise, not a repeat"
    );
    let engine = attention.engine().expect("the engine");
    let items = engine.items().collect::<Vec<_>>();
    assert_eq!(items.len(), 1, "the chain's item is open at the end");
    assert_eq!(items[0].occurrences, 1);
}

/// KR-REQ-25.17: the repeat of a rearm ends the item once.
///
/// The first rearm writes one record that ends the item. The same request sent again, because
/// its reply was lost, finds the chain past the generation it leaves and writes nothing.
#[tokio::test]
async fn the_repeat_of_a_rearm_ends_the_item_once() {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let service = open(journal.path(), &clock);
    let root = a_chain_that_ran_out(&service, 73).await;
    let endings = || {
        attention_types(journal.path())
            .iter()
            .filter(|kind| *kind == "attention.causal_rearmed")
            .count()
    };
    assert_eq!(endings(), 0);

    service
        .submit_rearm(root, test_grant_id(1), 0, 2_000)
        .expect("an authorised rearm");
    assert_eq!(endings(), 1, "the rearm ended the item");

    run_out(&service, root);
    service
        .submit_rearm(root, test_grant_id(1), 0, 3_000)
        .expect("the repeat is answered");
    assert_eq!(endings(), 1, "the repeat ended nothing a second time");
}

/// The kinds of the alerts a read of `workflow` shows (every workflow when none is named), after
/// the chain `root` was rearmed, and whether the journal held a record ending its item then.
async fn alerts_after_a_rearm(
    number: u8,
    workflow: Option<WorkflowId>,
) -> (Vec<kr_protocol::automation::WorkflowAlertKind>, bool) {
    let journal = tempfile::tempdir().expect("a journal directory");
    let clock = Arc::new(ManualClock::new(1_000));
    let service = open(journal.path(), &clock);
    let root = a_chain_that_ran_out(&service, number).await;
    service
        .submit_rearm(root, test_grant_id(1), 0, 3_800_000)
        .expect("an authorised rearm");
    let ending_is_pending = service
        .store()
        .pending_attention()
        .expect("the journal")
        .iter()
        .any(|record| {
            record.ends_condition && record.subject == AttentionSubject::CausalRoot(root)
        });
    let read = service
        .read(
            &kr_protocol::automation::WorkflowReadParams {
                workflow_id: Nullable::from(workflow),
                ..kr_protocol::automation::WorkflowReadParams::default()
            },
            None,
            3_900_000,
        )
        .expect("a read");
    (
        read.alerts.iter().map(|alert| alert.kind).collect(),
        ending_is_pending,
    )
}

/// KR-REQ-25.17: a read that selects nothing lists the alert of the chain's exhaustion and no
/// second alert for its rearm.
///
/// The record that ends the item stays in the journal for the attention state to take. It is not
/// an alert of its own, so the list does not grow by one for a chain that was put right.
#[tokio::test]
async fn the_alert_listing_shows_no_second_alert_for_a_rearm_in_a_whole_read() {
    let (kinds, ending_is_pending) = alerts_after_a_rearm(75, None).await;
    assert!(ending_is_pending, "the record that ends the item is owed");
    assert_eq!(
        kinds,
        [kr_protocol::automation::WorkflowAlertKind::CausalLimit]
    );
}

/// KR-REQ-25.17: a read that names the chain's workflow lists the same and no more.
#[tokio::test]
async fn the_alert_listing_shows_no_second_alert_for_a_rearm_in_a_narrowed_read() {
    let (kinds, ending_is_pending) = alerts_after_a_rearm(76, Some(test_wf_id(76))).await;
    assert!(ending_is_pending, "the record that ends the item is owed");
    assert_eq!(
        kinds,
        [kr_protocol::automation::WorkflowAlertKind::CausalLimit]
    );
}
