//! What a launch's clients get, for the cases that look for the launch's credential in it: what the
//! session's view is told, and what a paired device pulls of one instance.

use kr_protocol::ids::{ApplicationInstanceId, PendingResourceId};
use kr_protocol::projection::AgentInstanceEvent;
use kr_worker::broker::Broker;

use super::LIVENESS;
use super::session::{View, session};

/// What was read, each named for the assertion that reports it.
pub type Read = Vec<(&'static str, Vec<u8>)>;

/// Everything the session's view is sent until `stop` says that an announcement is the last one
/// wanted, serialised, and the announcements themselves. An announcement is serialised as the JSON
/// it travels as, output as its bytes, and anything else as its debug text.
pub fn told_until(
    runtime: &tokio::runtime::Runtime,
    view: &View,
    stop: impl Fn(&AgentInstanceEvent) -> bool,
) -> (Read, Vec<AgentInstanceEvent>) {
    use kr_worker::output::OutputDelivery;

    let mut stream = view.stream.lock().expect("the view's stream");
    let mut told = Vec::new();
    let mut announced = Vec::new();
    runtime.block_on(async {
        loop {
            let Ok(Some(delivery)) = tokio::time::timeout(LIVENESS, stream.recv()).await else {
                panic!("the view was not told what the case waits for");
            };
            stream.written(delivery.len());
            match delivery {
                OutputDelivery::AgentInstance { event, .. } => {
                    told.push((
                        "an instance announcement",
                        serde_json::to_vec(&*event).expect("an announcement is JSON"),
                    ));
                    let last = stop(&event);
                    announced.push(*event);
                    if last {
                        return;
                    }
                }
                OutputDelivery::Bytes { bytes, .. } | OutputDelivery::Screen { bytes, .. } => {
                    told.push(("terminal output", bytes.to_vec()));
                }
                other => told.push(("another delivery", format!("{other:?}").into_bytes())),
            }
        }
    });
    (told, announced)
}

/// What a paired device pulls of one instance while it is up, of the five answers the broker's own
/// functions serve: `agent.snapshot`, `agent.capabilities`, `agent.commands`, `agent.terminal_commands` and
/// `agent.approval.inspect`, for each pending resource and for one the broker does not hold. Each
/// answer is serialised as JSON, a refusal as its debug text. Where `holds_approval` is true the
/// instance has a pending approval, whose inspection must answer with its record, and where it is
/// false the instance has none. The inspection of a resource the broker does not hold must be
/// refused.
pub fn pulled_from_the_broker(
    broker: &Broker,
    instance: ApplicationInstanceId,
    holds_approval: bool,
) -> Read {
    use kr_protocol::agent::{
        AgentApprovalInspectParams, AgentCapabilitiesParams, AgentCommandsParams,
        AgentSnapshotParams, AgentTerminalCommandsParams,
    };
    use kr_protocol::scalars::{Nullable, Uuid};
    use kr_worker::history_filter::{HistoryFilter, ViewerScope};

    fn json<T: serde::Serialize, E: std::fmt::Debug>(answer: Result<T, E>) -> Vec<u8> {
        match answer {
            Ok(answer) => serde_json::to_vec(&answer).expect("an answer is JSON"),
            Err(refusal) => format!("{refusal:?}").into_bytes(),
        }
    }

    let subject = || kr_worker::broker::subject(session(), instance);
    let filter = HistoryFilter::new(ViewerScope::owner());
    let snapshot = broker.agent_snapshot(
        &AgentSnapshotParams {
            subject: subject(),
            from_node: Nullable::null(),
        },
        &filter,
        kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
    );
    let capabilities = broker.agent_capabilities(&AgentCapabilitiesParams { subject: subject() });
    let commands = broker.agent_commands(&AgentCommandsParams { subject: subject() });
    let terminal =
        broker.agent_terminal_commands(&AgentTerminalCommandsParams { subject: subject() });
    assert!(
        terminal.is_ok() && snapshot.is_ok() && capabilities.is_ok() && commands.is_ok(),
        "the control: the worker answers the four methods for a running instance"
    );
    let mut pulled = vec![
        ("the answer to agent.snapshot", json(snapshot)),
        ("the answer to agent.capabilities", json(capabilities)),
        ("the answer to agent.terminal_commands", json(terminal)),
        ("the answer to agent.commands", json(commands)),
    ];
    let mut pending: Vec<PendingResourceId> = broker
        .pending_resources()
        .iter()
        .map(|resource| resource.resource_id)
        .collect();
    assert_eq!(
        !pending.is_empty(),
        holds_approval,
        "the control: the instance holds a pending approval where the launch asks for one"
    );
    let absent = PendingResourceId::new(Uuid::from_bytes([0xab; 16]));
    pending.push(absent);
    for resource_id in pending {
        let inspected = broker.inspect_approval(
            &AgentApprovalInspectParams {
                subject: subject(),
                resource_id,
            },
            &filter,
        );
        assert!(
            resource_id == absent || inspected.is_ok(),
            "the control: the inspection of a resource the broker holds answers, as the \
             package decodes its approvals"
        );
        assert!(
            resource_id != absent || inspected.is_err(),
            "the control: a resource the broker does not hold is refused"
        );
        pulled.push(("the answer to agent.approval.inspect", json(inspected)));
    }
    pulled
}
