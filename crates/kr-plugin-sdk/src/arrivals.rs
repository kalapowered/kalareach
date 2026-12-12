//! The members that arrived in a definition of the schema inside a level.
//!
//! A release of one compatibility level reads and writes the frames of that level, and the check
//! of a level (`kr-protocol-gen --in-level`) holds the SDK's schema to every release of the level:
//! a member added to a definition is a difference. One kind of addition is not. A package carries
//! its own table and the host that reads it checks the package's `sdk_range` first, so a host that
//! predates a member refuses a package that holds it and misreads nothing. That holds for a member
//! only where absence keeps the earlier meaning, which no comparison of schemas can see, so the
//! members that qualify are listed here, one by one, each with the SDK version it arrived at.
//!
//! An entry is a promise about one member:
//!
//! * it is optional, and a table that does not state it means what a table meant before;
//! * it is left out when it holds nothing, so a table that does not use it is written with the
//!   same bytes as before;
//! * its definition belongs to the SDK alone, with no definition of that name in the protocol
//!   schema;
//! * its definition is reached only from documents a host reads after it has tested the package's
//!   `sdk_range`, which are the connector table and the presentation document, and never from the
//!   package manifest, the catalogue index or the publisher record, which an earlier host parses
//!   before it can refuse the package for its range and, for the index, whole;
//! * the SDK version rose in the release that added it, and a package that uses it states an
//!   `sdk_range` that starts at that version.
//!
//! The generator writes the table into the package contract, and the check of a level reads it
//! from the commit it checks and from every release it compares with: a member passes only where
//! the commit lists it at an SDK version above the earlier release's own, and the commit's own SDK
//! version is above that version too.

use serde_json::{Value, json};

/// One member that arrived in a definition of the schema inside a level.
#[derive(Clone, Copy, Debug)]
pub struct Arrival {
    /// The definition of the SDK's schema the member is in.
    pub definition: &'static str,
    /// The member's name.
    pub member: &'static str,
    /// The SDK version the member arrived at: the first release that has it.
    pub sdk_version: &'static str,
    /// Whether a connector table, as the JSON a package carries, holds the member anywhere. The
    /// package check uses it to refuse a package whose `sdk_range` admits an SDK that predates the
    /// member.
    pub carried_by: fn(&Value) -> bool,
}

/// The SDK version the route of a prompt's files (`OperationRoute.attachments`) arrived at.
///
/// A package that contributes attachments is held to it as well: no host before this one sends a
/// file of a prompt, so a contribution an earlier host reads is one it could never carry out.
pub const PROMPT_ATTACHMENTS: &str = "0.1.12";

/// The SDK version the route of the agent's own words (`Observation.agent_message`) arrived at.
pub const AGENT_MESSAGE: &str = "0.1.13";

/// Every member that arrived inside a level, in the order it did.
pub const ARRIVALS: &[Arrival] = &[
    Arrival {
        definition: "SelectionRoute",
        member: "hidden_when",
        sdk_version: "0.1.7",
        carried_by: |table| {
            table["observation"]["selections"]
                .as_array()
                .is_some_and(|routes| {
                    routes
                        .iter()
                        .any(|route| route.get("hidden_when").is_some())
                })
        },
    },
    Arrival {
        definition: "ConnectorManifest",
        member: "hook_events",
        sdk_version: "0.1.8",
        carried_by: |table| table.get("hook_events").is_some(),
    },
    Arrival {
        definition: "ConnectorManifest",
        member: "placement",
        sdk_version: "0.1.9",
        carried_by: |table| table.get("placement").is_some(),
    },
    // A release whose `sdk_range` has a prerelease part and that sets a pair of
    // `PERMITTED_VARIABLES` undeclared was read by a host that predates this member and is refused
    // by a host that has it: the check cannot decide such a range, so it never gets the pair.
    Arrival {
        definition: "ConnectorManifest",
        member: "launch_variables",
        sdk_version: crate::launch_variables::ARRIVAL,
        carried_by: |table| table.get("launch_variables").is_some(),
    },
    // A table that states `acp` is read by a host that predates the member as a table it cannot
    // parse, and a package whose `sdk_range` admits such a host is refused for its range first. A
    // table without it starts no agent in ACP mode, as before.
    Arrival {
        definition: "ConnectorManifest",
        member: "acp",
        sdk_version: crate::acp::ARRIVAL,
        carried_by: |table| table.get("acp").is_some(),
    },
    // Where the files of a prompt go. A table that does not state it writes a prompt as it did.
    Arrival {
        definition: "OperationRoute",
        member: "attachments",
        sdk_version: PROMPT_ATTACHMENTS,
        carried_by: |table| {
            table["operations"].as_object().is_some_and(|operations| {
                operations
                    .values()
                    .any(|route| route.get("attachments").is_some())
            })
        },
    },
    // The route that reports the agent's own words. A table that does not state it gives no words,
    // as before; a host that predates it refuses a package that states it for its range.
    Arrival {
        definition: "Observation",
        member: "agent_message",
        sdk_version: AGENT_MESSAGE,
        carried_by: |table| table["observation"].get("agent_message").is_some(),
    },
    // The commands the agent takes at its own terminal. A table that does not state them declares
    // none, as before; a host that predates the member refuses a package that states it for its
    // range.
    Arrival {
        definition: "ConnectorManifest",
        member: "terminal_commands",
        sdk_version: crate::terminal_commands::ARRIVAL,
        carried_by: |table| table.get("terminal_commands").is_some(),
    },
];

/// The table as the package contract carries it.
#[must_use]
pub fn table() -> Value {
    Value::Array(
        ARRIVALS
            .iter()
            .map(|arrival| {
                json!({
                    "definition": arrival.definition,
                    "member": arrival.member,
                    "sdk_version": arrival.sdk_version,
                })
            })
            .collect(),
    )
}
