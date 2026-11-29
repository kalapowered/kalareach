//! Workflow definition parsing, graph validation, and constraint enforcement.
//!
//! Section 25 defines workflow definitions as versioned JSON documents with an event trigger,
//! resource scope, typed action nodes, success/failure edges, deadlines, and an explicit grant
//! reference.
//!
//! Graph acyclicity is validated at install time. Nodes name an action kind this engine registers
//! and carry that kind's complete typed parameters, and arbitrary template code is refused. Shell
//! command nodes require both an explicit broad shell grant (`terminal.input`) and a declared
//! execution environment.

use std::collections::{HashMap, HashSet};

use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};

use kr_protocol::automation::{
    AttentionNoticeParams, DEFAULT_WORKFLOW_ACTION_WAIT_MS, DEFAULT_WORKFLOW_RUN_DEADLINE_MS,
    MAX_NOTICE_SUMMARY_BYTES, MAX_SHELL_COMMAND_BYTES, MAX_TEST_SUITE_BYTES, RequestReviewParams,
    RunTestsParams, ShellCommandParams, WorkflowActionKind, WorkflowDeadlines, WorkflowDefinition,
    WorkflowEdge, WorkflowNode, WorkflowResourceScope, WorkflowTrigger,
};
use kr_protocol::changeset::{
    AffectedVersion, ChangesetCaptureParams, ChangesetMaterializeParams, DestinationClass,
    SourceConsistency,
};
use kr_protocol::grant::Grant;
use kr_protocol::ids::{
    ChangeSetId, ChangeSetVersion, EnvironmentId, GrantId, SessionId, WorkflowId, WorkspaceId,
};
use kr_protocol::project::{InclusionChoice, WorkspaceKind};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session::SessionCreateParams;

use crate::error::{AutomationError, Result};

/// The event a successful node of a registered kind produces, which is what a trigger names.
///
/// The only events a workflow can raise are the ones the host records when a node it dispatched
/// succeeds, and the type is fixed by the node's action kind. A definition therefore cannot mint
/// an event type of its choosing, just as it cannot mint an event identifier: the identifier of a
/// derived trigger is the action identifier the journal gave the node that produced it. A notice
/// produces no event.
#[must_use]
pub const fn produced_event(action_kind: WorkflowActionKind) -> Option<&'static str> {
    Some(match action_kind {
        WorkflowActionKind::ShellCommand => "command.completed",
        WorkflowActionKind::RunTests => "tests.passed",
        WorkflowActionKind::RequestReview => "review.completed",
        WorkflowActionKind::CreateSession => "session.created",
        WorkflowActionKind::MaterializeChangeset => "changeset.materialized",
        WorkflowActionKind::ApplyDiff => "diff.applied",
        WorkflowActionKind::CaptureChangeset => "changeset.captured",
        WorkflowActionKind::AttentionNotice => return None,
    })
}

/// Whether a node of `action_kind` creates a session of its own, which spends the chain's
/// session allowance and needs the right to create one.
///
/// A review node does: it asks for a session of its own.
#[must_use]
pub const fn creates_session(action_kind: WorkflowActionKind) -> bool {
    matches!(
        action_kind,
        WorkflowActionKind::ShellCommand
            | WorkflowActionKind::RunTests
            | WorkflowActionKind::RequestReview
            | WorkflowActionKind::CreateSession
    )
}

/// Whether a node of `action_kind` runs a command as the root of a session it creates, and closes
/// that session when it settles: the kinds that type into a shell account.
#[must_use]
pub const fn runs_a_command(action_kind: WorkflowActionKind) -> bool {
    matches!(
        action_kind,
        WorkflowActionKind::ShellCommand | WorkflowActionKind::RunTests
    )
}

/// Whether a node of `action_kind` asks the rights of a program start, as the root of a session it
/// creates: a definition that holds one is offered only where this platform can launch a program
/// that way. A command is run through a POSIX shell, and a review asks for the reviewer agent's
/// program.
#[must_use]
pub const fn needs_root_program(action_kind: WorkflowActionKind) -> bool {
    runs_a_command(action_kind) || matches!(action_kind, WorkflowActionKind::RequestReview)
}

/// What one action of `action_kind` spends of its chain's managed allowance.
///
/// No kind this engine carries out spends one, so a chain that inherited no managed allowance
/// runs every kind; a kind that spends one is held to what its chain inherited.
#[must_use]
pub const fn managed_spend(action_kind: WorkflowActionKind) -> u64 {
    let _ = action_kind;
    0
}

/// Validates a workflow definition against everything that must hold before it is installed.
///
/// The order is from the shape of the document outwards, so the refusal names the first thing
/// that is actually wrong with it:
///
/// 1. The document: a name, at least one node, and unique and non-empty node identifiers. A node
///    naming a kind this engine does not register never reaches here: it is refused when the
///    definition is read.
/// 2. The graph: edges that point at real nodes, and no cycle.
/// 3. The parameters: valid JSON, exactly the kind's own typed parameters with no field they do
///    not have, every name they carry non-empty and bounded, and free of template markers even
///    when the raw JSON escaped them.
/// 4. The shell grant: a `shell_command` node needs a declared execution environment, and the
///    definition's own grant has to be a broad shell grant that admits that environment.
///
/// `grant` is the grant the definition names, as the host read it from its own store. There is no
/// way to validate a definition without one: a shell node is never admitted on the strength of a
/// document naming a grant identifier.
pub fn validate_definition(definition: &WorkflowDefinition, grant: &Grant) -> Result<()> {
    if definition.name.trim().is_empty() {
        return Err(AutomationError::InvalidArgument(
            "a workflow definition needs a name".to_owned(),
        ));
    }
    if definition.nodes.is_empty() {
        return Err(AutomationError::InvalidArgument(
            "a workflow definition needs at least one action node".to_owned(),
        ));
    }
    // Section 17's per-workflow deadlines are the most a definition may give itself: a
    // definition may shorten them, and may neither lengthen them nor set one to nothing.
    let deadlines = definition.deadlines;
    if !(1..=DEFAULT_WORKFLOW_RUN_DEADLINE_MS).contains(&deadlines.run_deadline_ms.get()) {
        return Err(AutomationError::InvalidArgument(format!(
            "a run deadline is 1 to {DEFAULT_WORKFLOW_RUN_DEADLINE_MS} milliseconds"
        )));
    }
    if !(1..=DEFAULT_WORKFLOW_ACTION_WAIT_MS).contains(&deadlines.action_wait_ms.get()) {
        return Err(AutomationError::InvalidArgument(format!(
            "an action's wait is 1 to {DEFAULT_WORKFLOW_ACTION_WAIT_MS} milliseconds"
        )));
    }

    let mut node_ids = HashSet::new();
    for node in &definition.nodes {
        if node.node_id.trim().is_empty() {
            return Err(AutomationError::InvalidArgument(
                "a node identifier cannot be empty".to_owned(),
            ));
        }
        if !node_ids.insert(&node.node_id) {
            return Err(AutomationError::InvalidArgument(format!(
                "duplicate node identifier: {}",
                node.node_id
            )));
        }
    }

    validate_graph_acyclic(&definition.nodes, &definition.edges)?;

    let mut shell_nodes = Vec::new();
    for node in &definition.nodes {
        // A command runs as the root of a session through a POSIX shell, and a review asks the
        // rights of a program start for the reviewer's program. A platform that cannot launch a
        // program that way refuses a definition that holds either when it is offered, rather than
        // at each dispatch.
        if cfg!(windows) && needs_root_program(node.action_kind) {
            return Err(AutomationError::ActionUnavailable {
                action_kind: node.action_kind,
            });
        }
        validate_typed_action_params(&node.node_id, node.action_kind, &node.action_params)?;

        if node.action_kind == WorkflowActionKind::ShellCommand {
            let Some(env_id) = node.declared_environment.0 else {
                return Err(AutomationError::ShellGrantRequired {
                    detail: format!(
                        "node {} runs a shell command with no declared_environment",
                        node.node_id
                    ),
                });
            };
            shell_nodes.push((&node.node_id, env_id));
        }
    }

    if !shell_nodes.is_empty() {
        validate_shell_grant(definition, &shell_nodes, grant)?;
    }

    Ok(())
}

/// Checks that a definition with shell nodes carries the broad shell grant it claims.
fn validate_shell_grant(
    definition: &WorkflowDefinition,
    shell_nodes: &[(&String, EnvironmentId)],
    grant: &Grant,
) -> Result<()> {
    if grant.grant_id != definition.grant_reference {
        return Err(AutomationError::ShellGrantRequired {
            detail: format!(
                "grant {} is not the definition's grant {}",
                grant.grant_id, definition.grant_reference
            ),
        });
    }
    if !grant.actions.contains(&ActionRight::TerminalInput) {
        return Err(AutomationError::ShellGrantRequired {
            detail: format!(
                "grant {} does not carry terminal input, so it is not a broad shell grant",
                definition.grant_reference
            ),
        });
    }
    for (node_id, env_id) in shell_nodes {
        if !grant.environment_selector.admits(*env_id) {
            return Err(AutomationError::ShellGrantRequired {
                detail: format!(
                    "node {node_id} declares environment {env_id}, which grant {} does not admit",
                    definition.grant_reference
                ),
            });
        }
    }
    Ok(())
}

/// What a node's parameters are when read as the document they are.
pub(crate) enum Reading {
    /// A document in which no object names one of its fields twice.
    Document(serde_json::Value),
    /// A document in which some object does. A JSON reader that keeps one value for a name reads
    /// the last, while the text keeps every one, so what the parameters say depends on the reader.
    Repeats,
    /// Text that is not a JSON document.
    NotJson(serde_json::Error),
}

/// The message of the error a repeated name is read as.
const REPEATED_NAME: &str = "a parameter name is repeated";

/// A JSON value that is read only when no object in it repeats a name.
struct Unrepeated(serde_json::Value);

impl<'de> Deserialize<'de> for Unrepeated {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Reads;

        impl<'de> Visitor<'de> for Reads {
            type Value = serde_json::Value;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_bool<E: serde::de::Error>(
                self,
                value: bool,
            ) -> std::result::Result<Self::Value, E> {
                Ok(serde_json::Value::Bool(value))
            }

            fn visit_i64<E: serde::de::Error>(
                self,
                value: i64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(value.into())
            }

            fn visit_u64<E: serde::de::Error>(
                self,
                value: u64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(value.into())
            }

            fn visit_f64<E: serde::de::Error>(
                self,
                value: f64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(serde_json::Number::from_f64(value)
                    .map_or(serde_json::Value::Null, serde_json::Value::Number))
            }

            fn visit_str<E: serde::de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(serde_json::Value::String(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(serde_json::Value::String(value))
            }

            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(serde_json::Value::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(Unrepeated(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(serde_json::Value::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some(name) = map.next_key::<String>()? {
                    if fields.contains_key(&name) {
                        // Names no field: the name is part of what was sent.
                        return Err(A::Error::custom(REPEATED_NAME));
                    }
                    let Unrepeated(value) = map.next_value()?;
                    fields.insert(name, value);
                }
                Ok(serde_json::Value::Object(fields))
            }
        }

        deserializer.deserialize_any(Reads).map(Self)
    }
}

/// Reads a node's parameters, saying so when an object in them repeats a name.
pub(crate) fn read_parameters(text: &str) -> Reading {
    match serde_json::from_str::<Unrepeated>(text) {
        Ok(Unrepeated(value)) => Reading::Document(value),
        Err(error) if error.to_string().starts_with(REPEATED_NAME) => Reading::Repeats,
        Err(error) => Reading::NotJson(error),
    }
}

/// Validates a node's parameters against its kind's own typed parameters, and inspects every
/// decoded string value for template syntax.
fn validate_typed_action_params(
    node_id: &str,
    action_kind: WorkflowActionKind,
    params_json: &str,
) -> Result<()> {
    let invalid = |e: serde_json::Error| {
        AutomationError::InvalidArgument(format!(
            "node {node_id} action_params is not valid JSON: {e}"
        ))
    };
    // A create node's parameters can carry environment variables, and a name repeated in them
    // would hide the first copy from a reader that keeps one value for a name while the text
    // that is stored keeps both. The other kinds carry nothing of the kind, and a definition
    // already installed with a repeated name in one of them is still admitted when it runs.
    let parsed = if action_kind == WorkflowActionKind::CreateSession {
        match read_parameters(params_json) {
            Reading::Document(parsed) => parsed,
            Reading::Repeats => {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} action_params repeats a parameter name, so what it says \
                     depends on which copy a reader takes"
                )));
            }
            Reading::NotJson(e) => return Err(invalid(e)),
        }
    } else {
        serde_json::from_str(params_json).map_err(invalid)?
    };

    // Recursively check decoded strings for forbidden template patterns
    check_no_template_values(node_id, &parsed)?;

    // Each kind takes exactly its own typed parameters. A change-set node or a session node asks
    // for exactly what its method asks for, so its parameters are that method's own, and every
    // check that method makes on the request alone is made here too, so a node its method would
    // refuse whatever the host's state is refused when it is installed. What the method checks
    // against the host's live state is checked when the node runs. An apply node is the one
    // exception: the store keeps the shape its parameters had before a versioned reference
    // named the object it moves to, so the checks here are the ones that shape allows.
    match action_kind {
        WorkflowActionKind::ShellCommand => {
            let params: ShellCommandParams = typed_params(node_id, action_kind, &parsed)?;
            bounded(node_id, "command", &params.command, MAX_SHELL_COMMAND_BYTES)?;
        }
        WorkflowActionKind::RunTests => {
            let params: RunTestsParams = typed_params(node_id, action_kind, &parsed)?;
            bounded(node_id, "suite", &params.suite, MAX_TEST_SUITE_BYTES)?;
        }
        WorkflowActionKind::RequestReview => {
            let params: RequestReviewParams = typed_params(node_id, action_kind, &parsed)?;
            if params.workspace == WorkspaceKind::SharedExisting {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} reviews in a shared working tree, which a review node does \
                     not do in this release: choose the isolated workspace"
                )));
            }
        }
        WorkflowActionKind::CreateSession => {
            // Before the parameters are decoded: a decoder's own message quotes the value it could
            // not read, and the refusal is recorded with the action. A derived decoder reads the
            // values of the fields as an array as well as an object, so a node's parameters are an
            // object, whose field is looked for by name.
            if !parsed.is_object() {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} creates a session with parameters that are not an object: \
                     name each of them"
                )));
            }
            if parsed
                .get("environment_snapshot")
                .is_some_and(|variables| !variables.as_array().is_some_and(Vec::is_empty))
            {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} creates a session with environment variables of its own: a \
                     session a workflow creates takes this host's environment, so the node \
                     carries none"
                )));
            }
            let params: SessionCreateParams = typed_params(node_id, action_kind, &parsed)?;
            session_request_refusal(node_id, &params)?;
        }
        WorkflowActionKind::AttentionNotice => {
            let params: AttentionNoticeParams = typed_params(node_id, action_kind, &parsed)?;
            bounded(
                node_id,
                "summary",
                &params.summary,
                MAX_NOTICE_SUMMARY_BYTES,
            )?;
        }
        WorkflowActionKind::MaterializeChangeset => {
            typed_params::<ChangesetMaterializeParams>(node_id, action_kind, &parsed)?;
        }
        WorkflowActionKind::ApplyDiff => {
            // Before the parameters are decoded, and whatever the member holds, a null included:
            // the refusal names the member rather than quoting a decoder's complaint about it.
            if parsed
                .get("expected_reference")
                .is_some_and(|reference| reference.get("new_value").is_some())
            {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} names the object a versioned reference moves to (new_value): \
                     an apply_diff node does not carry that object in this release, and a stored \
                     node keeps the parameters earlier releases read"
                )));
            }
            let params: StoredApplyParams = typed_params(node_id, action_kind, &parsed)?;
            apply_request_refusal(node_id, &params)?;
        }
        WorkflowActionKind::CaptureChangeset => {
            let params: ChangesetCaptureParams = typed_params(node_id, action_kind, &parsed)?;
            capture_request_refusal(node_id, &params)?;
        }
    }

    Ok(())
}

/// Refuses a session node whose parameters `session.create` refuses on the request alone: a
/// palette its presentation cannot take, and a geometry the terminal cannot open at. Both are the
/// checks the method itself makes.
fn session_request_refusal(node_id: &str, params: &SessionCreateParams) -> Result<()> {
    if let Some(reason) = params.palette_refusal() {
        return Err(AutomationError::InvalidArgument(format!(
            "node {node_id} creates a session session.create would refuse: {reason}"
        )));
    }
    if let Some(dimensions) = params.dimensions.0
        && let Err(refusal) = dimensions.validate()
    {
        return Err(AutomationError::InvalidArgument(format!(
            "node {node_id} creates a session at a geometry the terminal refuses: {refusal}"
        )));
    }
    Ok(())
}

/// Whether a definition has a node that applies a diff, judged by the node's kind and not by
/// whether its parameters decode.
#[must_use]
pub fn carries_an_apply_node(definition: &WorkflowDefinition) -> bool {
    definition
        .nodes
        .iter()
        .any(|node| node.action_kind == WorkflowActionKind::ApplyDiff)
}

/// The parameters of an `apply_diff` node as the workflows store keeps them.
///
/// An apply of a versioned reference names the object the reference moves to, and a stored node
/// cannot: the node is read again at every admission, by this host and by an earlier release after
/// a rollback, in the shape that release decodes, and a node of this release applies to a proposal
/// only, which moves no reference. The store therefore keeps this type and not the method's own.
/// A node that names an object to move to is refused when it is installed, and every node an
/// earlier release stored is read as it was.
///
/// Delete this type and [`StoredReference`] and decode the method's own parameters once a
/// released reader lets the workflows store keep the member and the store's version is raised for
/// it. The rule that a move names its object then applies at install only, since a stored node of
/// an earlier release carries none.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoredApplyParams {
    /// The change set whose content is applied.
    pub change_set_id: ChangeSetId,
    /// The exact version of it.
    pub version: ChangeSetVersion,
    /// Where it goes.
    pub destination: DestinationClass,
    /// The workspace the destination names, for every class but a bare proposal.
    pub workspace_id: Nullable<WorkspaceId>,
    /// The reference and its expected old value, for a versioned Git reference.
    pub expected_reference: Nullable<StoredReference>,
    /// What the request expects each affected path to hold now.
    pub affected: Vec<AffectedVersion>,
    /// Which of the version's changed paths to apply. Empty means all of them.
    pub paths: Vec<String>,
    /// Run the preflight and stop, whatever it finds.
    pub preflight_only: bool,
    /// The limitations of the chosen destination, as the caller was shown them.
    pub acknowledged_limitations: Vec<String>,
}

/// The reference a stored `apply_diff` node names, and the value it expects it at.
///
/// Removed with [`StoredApplyParams`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoredReference {
    /// The full reference name, such as `refs/heads/main`.
    pub name: String,
    /// The value it is expected to hold, or nothing when it is expected not to exist.
    pub expected_old_value: Nullable<String>,
}

/// Refuses an apply node whose parameters `diff.apply` refuses on the request alone, as far as a
/// stored node can meet them.
///
/// These are the refusals on the method's path before its first reading of the host that need
/// nothing a stored node lacks: the method reads the destination's workspace for every class; a
/// versioned reference needs the reference, the value it is expected to hold and a name the
/// method's reference rule admits; a direct apply to a shared working tree is chosen only after
/// every limitation of that class has been shown; and a proposal or a direct apply reads each
/// affected path through the transfer name rule and writes only paths the request describes. The
/// limitations and the name rule are the method's own, called rather than restated; the reference
/// rule is private to the method and restated here. What the method asks of the object a
/// versioned reference moves to is not asked: a stored node carries none, and a node that names a
/// reference or any destination but a proposal is refused when it is dispatched.
fn apply_request_refusal(node_id: &str, params: &StoredApplyParams) -> Result<()> {
    let refused = |why: &str| {
        Err(AutomationError::InvalidArgument(format!(
            "node {node_id} applies a version diff.apply would refuse: {why}"
        )))
    };
    if params.workspace_id.0.is_none() {
        return refused("an apply names the workspace whose destination it reads and writes");
    }
    match params.destination {
        DestinationClass::VersionedReference => {
            let Some(expected) = params.expected_reference.as_ref() else {
                return refused(
                    "an apply to a versioned reference names the reference and the value it \
                     expects it to hold",
                );
            };
            // The same rule the method holds a reference name to before any Git runs.
            if expected.name.is_empty()
                || expected.name.starts_with('-')
                || !expected
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/_-.".contains(&byte))
            {
                return refused(
                    "a reference is named with letters, digits and `/`, `_`, `-` and `.`",
                );
            }
        }
        DestinationClass::Proposal | DestinationClass::SharedExisting => {
            if params.destination == DestinationClass::SharedExisting && !params.preflight_only {
                for limitation in kr_changeset::apply::limitations(DestinationClass::SharedExisting)
                {
                    if !params.acknowledged_limitations.contains(&limitation) {
                        return refused(&format!(
                            "a direct apply to a shared working tree acknowledges every \
                             limitation of that destination, and this one is missing: \
                             {limitation}"
                        ));
                    }
                }
            }
            // The preflight reads what each affected path holds beneath the destination's own
            // handle, through the same name rule, and a name that rule refuses is one it can never
            // read, whatever the destination holds.
            for (position, affected) in params.affected.iter().enumerate() {
                if let Err(escape) = kr_transfer::RelativeName::parse(&affected.path) {
                    return refused(&format!(
                        "affected path {} is not a name beneath the destination: {escape}",
                        position + 1
                    ));
                }
            }
            // Every path the apply writes is one the request says what it expects to find at, so
            // a path asked for by name and not described is refused whatever the version holds:
            // one the version does not hold, and one the preflight could not check.
            for (position, path) in params.paths.iter().enumerate() {
                if !params
                    .affected
                    .iter()
                    .any(|affected| affected.path == *path)
                {
                    return refused(&format!(
                        "path {} is asked for by name and is not among the affected paths the \
                         request says what it expects to find at",
                        position + 1
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Refuses a capture node whose parameters `changeset.capture` refuses on the request alone: an
/// atomic snapshot is a capture of the base commit's own tree, so a policy that would include
/// uncommitted work cannot be served one.
fn capture_request_refusal(node_id: &str, params: &ChangesetCaptureParams) -> Result<()> {
    if params.required_consistency.0 == Some(SourceConsistency::AtomicSnapshot) {
        for (choice, what) in [
            (params.policy.dirty_files, "uncommitted changes"),
            (params.policy.untracked_files, "untracked files"),
            (params.policy.generated_artefacts, "ignored files"),
        ] {
            if choice == InclusionChoice::Include {
                return Err(AutomationError::InvalidArgument(format!(
                    "node {node_id} requires an atomic snapshot and includes {what}, which are in \
                     no Git object of the base commit"
                )));
            }
        }
    }
    Ok(())
}

/// Refuses a name a node carries that is empty or longer than its kind allows.
fn bounded(node_id: &str, field: &str, value: &str, max_bytes: usize) -> Result<()> {
    if value.trim().is_empty() || value.len() > max_bytes {
        return Err(AutomationError::InvalidArgument(format!(
            "node {node_id} needs a {field} of 1 to {max_bytes} bytes"
        )));
    }
    Ok(())
}

/// Decodes one node's parameters into the type its action kind is dispatched with, or the type
/// the store keeps for an apply node.
fn typed_params<T: serde::de::DeserializeOwned>(
    node_id: &str,
    action_kind: WorkflowActionKind,
    parsed: &serde_json::Value,
) -> Result<T> {
    serde_json::from_value(parsed.clone()).map_err(|error| {
        AutomationError::InvalidArgument(format!(
            "node {node_id} does not carry the parameters {action_kind} takes: {error}"
        ))
    })
}

/// Returns the workspace a node acts on, when its action kind names one.
///
/// A capture reads one workspace and an apply writes one. That is the resource the node's effect
/// touches, so it is the one a definition's declared scope and the grant's own selectors have to
/// admit.
#[must_use]
pub fn node_workspace(node: &WorkflowNode) -> Option<WorkspaceId> {
    match node.action_kind {
        WorkflowActionKind::CaptureChangeset => {
            serde_json::from_str::<ChangesetCaptureParams>(&node.action_params)
                .ok()
                .map(|params| params.workspace_id)
        }
        WorkflowActionKind::ApplyDiff => {
            serde_json::from_str::<StoredApplyParams>(&node.action_params)
                .ok()
                .and_then(|params| params.workspace_id.0)
        }
        _ => None,
    }
}

/// Returns the session a capture node records its version for, when it names one.
///
/// A version recorded for a session is review work in that session, so the session is a resource
/// the node's effect touches, and the grant has to select it.
#[must_use]
pub fn node_session(node: &WorkflowNode) -> Option<SessionId> {
    match node.action_kind {
        WorkflowActionKind::CaptureChangeset => {
            serde_json::from_str::<ChangesetCaptureParams>(&node.action_params)
                .ok()
                .and_then(|params| params.session_id.0)
        }
        _ => None,
    }
}

/// Returns true when a `create_session` node names the shell its session runs, which any session
/// creation can but which, from a workflow, runs a program the definition chose.
#[must_use]
pub fn node_names_a_shell(node: &WorkflowNode) -> bool {
    node.action_kind == WorkflowActionKind::CreateSession
        && serde_json::from_str::<SessionCreateParams>(&node.action_params)
            .ok()
            .is_some_and(|params| params.shell.is_present())
}

/// Returns the environment a node creates a session in, when its action kind creates one.
#[must_use]
pub fn node_environment(node: &WorkflowNode) -> Option<EnvironmentId> {
    match node.action_kind {
        WorkflowActionKind::CreateSession => {
            serde_json::from_str::<SessionCreateParams>(&node.action_params)
                .ok()
                .map(|params| params.environment_id)
        }
        _ => None,
    }
}

/// Recursively checks that no JSON value contains arbitrary template code or script interpolation.
fn check_no_template_values(node_id: &str, val: &serde_json::Value) -> Result<()> {
    const FORBIDDEN_PATTERNS: &[&str] =
        &["{{", "}}", "${", "$(", "<%", "%>", "eval(", "exec(", "`"];

    match val {
        serde_json::Value::String(s) => {
            for pattern in FORBIDDEN_PATTERNS {
                if s.contains(pattern) {
                    return Err(AutomationError::TemplateCodeRejected {
                        node_id: node_id.to_owned(),
                    });
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                check_no_template_values(node_id, item)?;
            }
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                for pattern in FORBIDDEN_PATTERNS {
                    if key.contains(pattern) {
                        return Err(AutomationError::TemplateCodeRejected {
                            node_id: node_id.to_owned(),
                        });
                    }
                }
                check_no_template_values(node_id, item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Validates that the graph of nodes and edges is a directed acyclic graph (DAG).
fn validate_graph_acyclic(nodes: &[WorkflowNode], edges: &[WorkflowEdge]) -> Result<()> {
    let node_set: HashSet<&str> = nodes.iter().map(|n| n.node_id.as_str()).collect();

    // Adjacency list: from_node -> Vec<to_node>
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in nodes {
        adj.insert(n.node_id.as_str(), Vec::new());
    }

    for edge in edges {
        if !node_set.contains(edge.from_node.as_str()) {
            return Err(AutomationError::InvalidArgument(format!(
                "edge references non-existent from_node '{}'",
                edge.from_node
            )));
        }
        if !node_set.contains(edge.to_node.as_str()) {
            return Err(AutomationError::InvalidArgument(format!(
                "edge references non-existent to_node '{}'",
                edge.to_node
            )));
        }
        if edge.from_node == edge.to_node {
            return Err(AutomationError::CyclicGraph {
                detail: format!("self-loop on node '{}'", edge.from_node),
            });
        }
        adj.entry(edge.from_node.as_str())
            .or_default()
            .push(edge.to_node.as_str());
    }

    // Standard three-color DFS cycle detection:
    // 0: Unvisited (white)
    // 1: Visiting (grey, currently in recursion stack)
    // 2: Visited (black, completed)
    let mut state: HashMap<&str, u8> = HashMap::new();

    fn dfs<'a>(
        u: &'a str,
        adj: &HashMap<&'a str, Vec<&'a str>>,
        state: &mut HashMap<&'a str, u8>,
        path: &mut Vec<&'a str>,
    ) -> Result<()> {
        state.insert(u, 1);
        path.push(u);

        if let Some(neighbors) = adj.get(u) {
            for &v in neighbors {
                match state.get(v).copied().unwrap_or(0) {
                    1 => {
                        // Found cycle
                        let cycle_start = path.iter().position(|&node| node == v).unwrap_or(0);
                        let cycle = path[cycle_start..].join(" -> ") + " -> " + v;
                        return Err(AutomationError::CyclicGraph {
                            detail: format!("cycle detected: {cycle}"),
                        });
                    }
                    0 => {
                        dfs(v, adj, state, path)?;
                    }
                    _ => {}
                }
            }
        }

        path.pop();
        state.insert(u, 2);
        Ok(())
    }

    let mut path = Vec::new();
    for node in nodes {
        let node_id = node.node_id.as_str();
        if state.get(node_id).copied().unwrap_or(0) == 0 {
            dfs(node_id, &adj, &mut state, &mut path)?;
        }
    }

    Ok(())
}

/// Helper to create a valid workflow definition for tests and runtime.
pub fn create_workflow_definition(
    workflow_id: WorkflowId,
    revision: u64,
    name: &str,
    grant_reference: GrantId,
    nodes: Vec<WorkflowNode>,
    edges: Vec<WorkflowEdge>,
) -> WorkflowDefinition {
    WorkflowDefinition {
        workflow_id,
        revision: U64::new(revision),
        name: name.to_owned(),
        description: kr_protocol::scalars::Nullable::null(),
        trigger: WorkflowTrigger {
            event_type: "manual".to_owned(),
        },
        resource_scope: WorkflowResourceScope::default(),
        nodes,
        edges,
        deadlines: WorkflowDeadlines::default(),
        grant_reference,
        explicit_recurrence: false,
        enabled: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::automation::EdgeCondition;
    use kr_protocol::ids::{EnvironmentId, GrantId, WorkflowId};
    use kr_protocol::scalars::{Nullable, Uuid};

    fn dummy_workflow_id() -> WorkflowId {
        WorkflowId::new(Uuid::from_bytes([1; 16]))
    }

    fn dummy_grant_id() -> GrantId {
        GrantId::new(Uuid::from_bytes([2; 16]))
    }

    fn _dummy_env_id() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([3; 16]))
    }

    /// The definition's own grant, carrying every right and covering every environment.
    ///
    /// These tests are about the document, so the grant is the one that lets the document itself
    /// decide the outcome. What a narrower grant refuses is [`crate::authority`]'s subject.
    fn dummy_grant() -> Grant {
        crate::authority::grant_of(dummy_grant_id(), ActionRight::ALL)
    }

    #[test]
    fn valid_acyclic_graph_passes() {
        let n1 = crate::fixtures::node("test", WorkflowActionKind::RunTests);
        let n2 = crate::fixtures::node("review", WorkflowActionKind::RequestReview);
        let e1 = WorkflowEdge {
            from_node: "test".to_owned(),
            to_node: "review".to_owned(),
            condition: EdgeCondition::Success,
        };

        let def = create_workflow_definition(
            dummy_workflow_id(),
            1,
            "ci-workflow",
            dummy_grant_id(),
            vec![n1, n2],
            vec![e1],
        );

        assert!(validate_definition(&def, &dummy_grant()).is_ok());
    }

    /// A command node and a review node ask the rights of a program start in a session they
    /// create, and every node that creates a session charges one to its chain.
    #[test]
    fn the_kinds_that_start_a_root_program_and_that_charge_a_session() {
        use WorkflowActionKind::{
            ApplyDiff, AttentionNotice, CaptureChangeset, CreateSession, MaterializeChangeset,
            RequestReview, RunTests, ShellCommand,
        };
        for (kind, root_program, charges_a_session) in [
            (ShellCommand, true, true),
            (RunTests, true, true),
            (RequestReview, true, true),
            (CreateSession, false, true),
            (AttentionNotice, false, false),
            (MaterializeChangeset, false, false),
            (ApplyDiff, false, false),
            (CaptureChangeset, false, false),
        ] {
            assert_eq!(needs_root_program(kind), root_program, "{kind}");
            assert_eq!(creates_session(kind), charges_a_session, "{kind}");
        }
        assert!(
            !runs_a_command(RequestReview),
            "a review's reviewer is not a command typed into a shell account"
        );
    }

    #[test]
    fn cyclic_graph_is_rejected() {
        let n1 = crate::fixtures::node("a", WorkflowActionKind::RunTests);
        let n2 = crate::fixtures::node("b", WorkflowActionKind::RequestReview);
        let e1 = WorkflowEdge {
            from_node: "a".to_owned(),
            to_node: "b".to_owned(),
            condition: EdgeCondition::Success,
        };
        let e2 = WorkflowEdge {
            from_node: "b".to_owned(),
            to_node: "a".to_owned(),
            condition: EdgeCondition::Success,
        };

        let def = create_workflow_definition(
            dummy_workflow_id(),
            1,
            "cyclic-workflow",
            dummy_grant_id(),
            vec![n1, n2],
            vec![e1, e2],
        );

        let err = validate_definition(&def, &dummy_grant()).unwrap_err();
        assert!(matches!(err, AutomationError::CyclicGraph { .. }));
    }

    #[test]
    fn arbitrary_template_syntax_is_rejected() {
        let mut n1 = crate::fixtures::node("templated", WorkflowActionKind::RunTests);
        n1.action_params = n1.action_params.replace("unit", "{{ run_all }}");
        let def = create_workflow_definition(
            dummy_workflow_id(),
            1,
            "template-workflow",
            dummy_grant_id(),
            vec![n1],
            vec![],
        );

        let err = validate_definition(&def, &dummy_grant()).unwrap_err();
        assert!(matches!(err, AutomationError::TemplateCodeRejected { .. }));
    }

    #[test]
    fn shell_command_node_requires_declared_environment() {
        let mut n1 = crate::fixtures::node("shell", WorkflowActionKind::ShellCommand);
        n1.declared_environment = Nullable::null(); // Missing environment
        let def = create_workflow_definition(
            dummy_workflow_id(),
            1,
            "shell-workflow",
            dummy_grant_id(),
            vec![n1],
            vec![],
        );

        let err = validate_definition(&def, &dummy_grant()).unwrap_err();
        assert!(matches!(err, AutomationError::ShellGrantRequired { .. }));
    }
}
