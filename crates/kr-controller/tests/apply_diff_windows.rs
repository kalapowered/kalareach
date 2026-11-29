//! An `apply_diff` node on Windows, where the proposal path has no case yet.
//!
//! The kind is refused by name there, as the command kinds are, until a case shows the apply on
//! that platform. The refusal is a failed node and nothing else: no version is read and none is
//! written. The case runs at a paired device's door, whose workflow acts under the device's own
//! grant, and needs no workspace: a node the host refuses by kind reads none of what it names.

#![cfg(windows)]

mod net_support;

use kr_crypto::keys::DeviceKeys;
use kr_protocol::automation::{
    NodeStatus, WorkflowActionKind, WorkflowDeadlines, WorkflowDefinition, WorkflowEnableParams,
    WorkflowInstallParams, WorkflowNode, WorkflowReadParams, WorkflowReadResult,
    WorkflowResourceScope, WorkflowRunParams, WorkflowRunResult, WorkflowRunStatus,
    WorkflowTrigger,
};
use kr_protocol::changeset::{DestinationClass, DiffApplyParams};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::ids::{ChangeSetId, ChangeSetVersion, WorkflowId, WorkspaceId};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable, U64, Uuid};

/// Runs one automation mutation as the paired device and returns what the daemon answered.
async fn mutate<P: serde::Serialize + ?Sized>(
    session: &kr_client::session::Session,
    host: &net_support::Host,
    method: Method,
    params: &P,
) -> ParamsValue {
    session
        .mutate(
            method,
            ActionTarget::environment(host.environment_id),
            None,
            &ParamsValue::empty(),
            params,
            DurationMs::new(60_000),
        )
        .await
        .unwrap_or_else(|refusal| panic!("{method:?} is answered: {refusal}"))
        .result()
        .cloned()
        .expect("an automation mutation answers with its result")
}

/// KR-REQ-18.04: an apply node a device's workflow reaches on Windows fails, and the run says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_node_is_refused_by_name_on_windows() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[ActionRight::AutomationManage, ActionRight::FilesApplyDiff]),
    )
    .await;
    let session = net_support::connect(&host, &device, &record).await;

    let params = DiffApplyParams {
        change_set_id: ChangeSetId::new(Uuid::from_bytes([0x33; 16])),
        version: ChangeSetVersion::new(1),
        destination: DestinationClass::Proposal,
        workspace_id: Nullable::some(WorkspaceId::new(Uuid::from_bytes([0x34; 16]))),
        expected_reference: Nullable::null(),
        affected: Vec::new(),
        paths: Vec::new(),
        preflight_only: false,
        acknowledged_limitations: Vec::new(),
    };
    let document = WorkflowDefinition {
        workflow_id: WorkflowId::new(Uuid::from_bytes([0x61; 16])),
        revision: U64::new(1),
        name: "applies a version".to_owned(),
        description: Nullable::null(),
        trigger: WorkflowTrigger {
            event_type: "manual".to_owned(),
        },
        resource_scope: WorkflowResourceScope::default(),
        nodes: vec![WorkflowNode {
            node_id: "apply".to_owned(),
            action_kind: WorkflowActionKind::ApplyDiff,
            action_params: serde_json::to_string(&params).expect("the node's parameters"),
            declared_environment: Nullable::null(),
        }],
        edges: Vec::new(),
        deadlines: WorkflowDeadlines::default(),
        grant_reference: record.grant.grant_id,
        enabled: false,
        explicit_recurrence: false,
    };
    mutate(
        &session,
        &host,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            definition: document.clone(),
            grant_reference: document.grant_reference,
        },
    )
    .await;
    mutate(
        &session,
        &host,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
        },
    )
    .await;
    let run: WorkflowRunResult = mutate(
        &session,
        &host,
        Method::WorkflowRun,
        &WorkflowRunParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            event_id: "evt-apply-on-windows".to_owned(),
            event_type: "manual".to_owned(),
            event_payload: Nullable::null(),
        },
    )
    .await
    .to_typed()
    .expect("a run result");
    assert_eq!(
        run.status,
        WorkflowRunStatus::Failed,
        "the kind is refused by name, which fails the node and the run: {run:?}"
    );
    let read: WorkflowReadResult = session
        .read(
            Method::WorkflowRead,
            &WorkflowReadParams {
                workflow_id: Nullable::some(document.workflow_id),
                revision: Nullable::some(document.revision),
                run_id: Nullable::some(run.run_id),
                causal_root_id: Nullable::null(),
            },
        )
        .await
        .expect("a device reads its own run");
    assert_eq!(read.node_receipts[0].status, NodeStatus::Failed);
    assert!(
        read.node_receipts[0].output.0.is_none(),
        "a refused node produced nothing"
    );

    host.stop().await;
}
