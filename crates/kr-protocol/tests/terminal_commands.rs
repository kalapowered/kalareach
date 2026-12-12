//! The read of an agent's terminal commands: its row beside the standing read's, and the spelling
//! of its answer.
//!
//! A package declares the commands that its agent takes at its own terminal, and a device that may
//! view the session reads them through `agent.terminal_commands`. The standing read,
//! `agent.commands`, stays as it is. These cases hold the new row to the standing one in everything
//! that decides who may ask, and hold the three states of the answer to the words a page reads.

use kr_protocol::agent::{
    AgentBindingState, AgentTerminalCommand, AgentTerminalCommandsResult,
    AgentTerminalCommandsState,
};
use kr_protocol::authority::EffectClass;
use kr_protocol::broker::IntegrationMode;
use kr_protocol::ids::AgentBindingRevision;
use kr_protocol::method::{MethodGroup, lookup};
use kr_protocol::scalars::Nullable;
use serde_json::json;

/// The new read has the standing read's right, doors, selectors, history bound and capability, so a
/// device that may not ask for one is refused the other for the same reason.
#[test]
fn the_read_of_terminal_commands_has_the_standing_reads_row() {
    let standing = lookup("agent.commands").expect("the standing read is listed");
    let read = lookup("agent.terminal_commands").expect("the new read is listed");
    assert_eq!(read.effect, EffectClass::Read);
    assert_eq!(read.group, MethodGroup::AgentState);
    assert_eq!(read.required_rights, standing.required_rights);
    assert_eq!(read.ingress, standing.ingress);
    assert_eq!(read.resource_selectors, standing.resource_selectors);
    assert_eq!(read.history_filter, standing.history_filter);
    assert_eq!(read.freshness, standing.freshness);
    assert_eq!(read.confirmation, standing.confirmation);
    assert_eq!(read.idempotency, standing.idempotency);
    assert_eq!(read.capability, standing.capability);
}

/// The three states are spelled as the page reads them.
#[test]
fn the_three_states_are_spelled_as_the_page_reads_them() {
    for (state, spelled) in [
        (AgentTerminalCommandsState::Listed, "listed"),
        (
            AgentTerminalCommandsState::BuildNotQualified,
            "build_not_qualified",
        ),
        (AgentTerminalCommandsState::NoneDeclared, "none_declared"),
    ] {
        assert_eq!(
            serde_json::to_value(state).expect("the state serialises"),
            json!(spelled)
        );
        let read: AgentTerminalCommandsState =
            serde_json::from_value(json!(spelled)).expect("the state reads back");
        assert_eq!(read, state);
    }
    assert!(
        serde_json::from_value::<AgentTerminalCommandsState>(json!("qualified")).is_err(),
        "a state this build does not know is refused"
    );
}

/// An entry is a name and a summary and nothing else, and a result holds the binding, the state
/// and the entries.
#[test]
fn an_entry_is_a_name_and_a_summary() {
    let entry = AgentTerminalCommand {
        name: "help".to_owned(),
        summary: "Shows the shortcuts.".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&entry).expect("the entry serialises"),
        json!({ "name": "help", "summary": "Shows the shortcuts." })
    );
    assert!(
        serde_json::from_value::<AgentTerminalCommand>(
            json!({ "name": "help", "summary": "Shows the shortcuts.", "runs": true })
        )
        .is_err(),
        "an entry with another member is refused"
    );
    let result = serde_json::to_value(AgentTerminalCommandsResult {
        binding: AgentBindingState {
            binding_revision: AgentBindingRevision::new(1),
            thread_id: Nullable::null(),
            turn_id: Nullable::null(),
            profile_id: Nullable::null(),
            mode: IntegrationMode::NativeTerminal,
            rich_mutations_suspended: false,
            suspension_reason: Nullable::null(),
        },
        state: AgentTerminalCommandsState::Listed,
        commands: vec![entry],
    })
    .expect("the result serialises");
    let mut extra = result.clone();
    extra["extra"] = json!(true);
    assert!(serde_json::from_value::<AgentTerminalCommandsResult>(extra).is_err());
    let mut members: Vec<_> = result
        .as_object()
        .expect("the result is an object")
        .keys()
        .cloned()
        .collect();
    members.sort();
    assert_eq!(members, ["binding", "commands", "state"]);
}
