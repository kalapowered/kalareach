//! The workflow journal: the environment store for definitions, runs, node receipts, causal
//! budgets, the action record and the attention outbox.
//!
//! Section 24 makes this journal the authoritative owner of workflow definitions, runs, node
//! receipts and causal budgets:
//! - It is this crate's own SQLite store in the environment's state directory, opened and owned by
//!   the crate. The state directory rather than the runtime one, because a causal budget has to
//!   survive a reboot and a runtime directory does not.
//! - The trigger, the run, its budget reservation and the action that asked for them commit
//!   together in one local transaction.
//! - Triggers are deduplicated by `(workflow_id, definition_revision, event_id)`.
//! - Budgets survive restart and reboot.
//!
//! # One transaction per action
//!
//! Every mutation a caller submits is an action, and everything the journal does for it happens
//! in one transaction ([`WorkflowStore::act`]):
//!
//! 1. The record an earlier submission of the same action left is looked for. When there is one,
//!    it is the answer, and nothing else happens.
//! 2. The admission the caller was accepted under is asked again, immediately before the first
//!    write. [`Journal`] asks it itself, so no write can happen without it.
//! 3. The effect is written.
//! 4. What the action came to is written beside it.
//!
//! There is therefore no moment at which an effect exists without its record. A repeat is always
//! answered from the record rather than performed again, and there is no half-finished claim for a
//! later attempt to take over or to report as still running.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};

use kr_protocol::automation::{
    NodeOutput, NodeReceiptSummary, NodeStatus, WorkflowActionKind, WorkflowDefinition,
    WorkflowDefinitionSummary, WorkflowRunStatus, WorkflowRunSummary,
};
use kr_protocol::error::ProtocolError;
use kr_protocol::ids::{ActionId, CausalRootId, GrantId, WorkflowId, WorkflowRunId};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};

use crate::admission::Placement;
use crate::budget::{CausalBudget, Inherited};
use crate::causal::CausalContext;
use crate::error::{AutomationError, Result};

/// Default file name for the workflow journal database.
pub const WORKFLOW_DB_NAME: &str = "workflows.db";

/// The schema version this build reads and writes.
///
/// It covers the rows as well as the tables, the stored events, definitions and node outputs among
/// them. Versions 1 to 5 were written only by builds that never reached an installed product, so no
/// installed journal holds any of them, and a journal at one of them is refused by name rather than
/// read as if its rows said what this build expects. Version 5 stores each node's output as its
/// kind's typed output rather than as text. Version 6 keeps the admissions the host-wide and
/// per-grant rates count, a run that waits for a slot as pending, the ceilings a chain inherited,
/// the descendants an exhausted chain refused, which an authorised rearm continues it from, and
/// the depth each generation of a chain began at. Version 7 stores no environment variable in a
/// create node: a definition that carried any came forward from version 6 without them. Version 8
/// is version 7 whose recorded refusals may name one more code: no table, column or row changes,
/// and no program of this release records that code. Version 9 says the journal has been through
/// the hold on stored `apply_diff` nodes: every revision that carried one, enabled, was paused when
/// the journal was first opened by a release that carries the kind out. A journal is raised to it
/// only when it holds such a node or is given one, so a host that never used the kind stays at the
/// base. Version 10 is a journal in which an authorised rearm ended a chain's attention item: the
/// stream holds the record that says so, which a release that does not know it cannot read. It has
/// no table or column change, and a journal is raised to it by its first rearm and never before.
pub const WORKFLOW_SCHEMA_VERSION: u32 = 10;

/// The version that says the hold on stored `apply_diff` nodes was made. A journal at it or above
/// is left as it is by the hold.
pub const WORKFLOW_HOLD_SCHEMA_VERSION: u32 = 9;

/// The version a new journal is made at, and the highest a journal can be at without the hold on
/// its stored `apply_diff` nodes having been made.
pub const WORKFLOW_BASE_SCHEMA_VERSION: u32 = 8;

/// The version whose journals [`WorkflowStore::open`] brings to the base version by the version
/// alone.
const SCHEMA_BEFORE_ONE_MORE_CODE: u32 = 7;

/// The version whose journals [`WorkflowStore::open`] brings forward to this build's.
const SCHEMA_WITH_VARIABLES: u32 = 6;

/// The oldest schema version this build brings forward; a journal below it is refused.
pub const WORKFLOW_OLDEST_SCHEMA_VERSION: u32 = SCHEMA_WITH_VARIABLES;

/// Where the environment variables are in the array form of a session's parameters: the values
/// of its fields in the order the type declares them, `environment_snapshot` the eighth.
const ENVIRONMENT_SNAPSHOT_POSITION: usize = 7;

/// The columns [`Journal::parse_run_record`] expects, in order.
const RUN_RECORD_COLUMNS: &str = "run_id, workflow_id, revision, causal_root_id, generation, depth,
            parent_run_id, parent_node_id";

/// The columns [`Journal::parse_run_summary`] expects, in order.
const RUN_SUMMARY_COLUMNS: &str = "run_id, workflow_id, revision, causal_root_id, depth, status,
            trigger_event_id, started_at_ms, ended_at_ms, parent_run_id, parent_node_id";

/// Reads an identifier the journal wrote, reporting a corrupt row rather than panicking on it.
fn parse_stored_uuid(value: &str) -> rusqlite::Result<kr_protocol::scalars::Uuid> {
    crate::parse_uuid(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

/// Splits an outcome into the part a transaction commits and the part that abandons it.
///
/// A refusal the host decided commits with whatever deciding it wrote, such as an exhausted budget
/// and the one attention event it owes, and comes back to the caller after the commit. Anything
/// else, a journal that could not write that event among them, abandons the transaction, so the
/// budget is never left marked as having raised an item that was not written.
fn decided(outcome: Result<()>) -> Result<Result<()>> {
    match outcome {
        Ok(()) => Ok(Ok(())),
        Err(error) if error.is_decided() => Ok(Err(error)),
        Err(error) => Err(error),
    }
}

/// A count or an instant as the journal stores it.
fn stored(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A definition revision as the journal keys it, or `None` for a number no revision can have.
///
/// A revision is stored exactly or not at all. Saturating it, as a count may be, would make every
/// number past the largest one the store holds name the revision stored there.
fn revision_key(revision: u64) -> Option<i64> {
    i64::try_from(revision).ok()
}

/// Durable record of a workflow run, and the host's only source of causal ancestry.
#[derive(Debug, Clone)]
pub struct StoredRunRecord {
    /// The unique identifier of the run.
    pub run_id: WorkflowRunId,
    /// The workflow definition identifier.
    pub workflow_id: WorkflowId,
    /// The workflow revision number.
    pub revision: u64,
    /// The causal root identifier.
    pub causal_root_id: CausalRootId,
    /// The causal budget generation the run belongs to.
    pub generation: u64,
    /// The causal depth in the tree.
    pub depth: u64,
    /// Optional parent run identifier.
    pub parent_run_id: Option<WorkflowRunId>,
    /// Optional parent node identifier.
    pub parent_node_id: Option<String>,
}

/// The event type of the attention record an exhausted causal chain leaves in the outbox.
pub const ATTENTION_CAUSAL_LIMIT: &str = "attention.causal_limit";
/// The event type of the attention record a workflow paused by one of its own limits or by a
/// refusal of its definition at admission leaves.
pub const ATTENTION_WORKFLOW_PAUSED: &str = "attention.workflow_paused";
/// The event type that ends the condition [`ATTENTION_WORKFLOW_PAUSED`] raised.
pub const ATTENTION_WORKFLOW_RESUMED: &str = "attention.workflow_resumed";
/// The event type that ends the condition [`ATTENTION_CAUSAL_LIMIT`] raised: the chain's budget
/// was rearmed.
pub const ATTENTION_CAUSAL_REARMED: &str = "attention.causal_rearmed";
/// The event type of an accepted trigger and the run it started.
pub const EVENT_RUN_ADMITTED: &str = "workflow.run_admitted";
/// The event type of a dispatched node's settled outcome.
pub const EVENT_NODE_SETTLED: &str = "workflow.node_settled";
/// The event type of a run that stopped: completed, failed, paused or cancelled.
pub const EVENT_RUN_SETTLED: &str = "workflow.run_settled";

/// The event types that raise an attention item or end one.
pub const ATTENTION_EVENTS: &[&str] = &[
    ATTENTION_CAUSAL_LIMIT,
    ATTENTION_CAUSAL_REARMED,
    ATTENTION_WORKFLOW_PAUSED,
    ATTENTION_WORKFLOW_RESUMED,
];

/// The name the attention consumer registers under.
pub const ATTENTION_CONSUMER: &str = "attention";

/// The subsystem every event of this journal's stream comes from.
pub const EVENT_SOURCE: &str = "automation";

/// The content class of every event of this journal's stream: identifiers and states, never
/// anything a node, a terminal or a model produced.
pub const EVENT_CONTENT: &str = "identifiers";

/// The actor an event names when the host's own transition caused it rather than a caller's action.
pub const HOST_ACTOR: &str = "host";

/// A run's place in its causal chain, as an event carries it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventChain {
    /// The chain's root.
    pub causal_root_id: CausalRootId,
    /// The budget generation the run belongs to.
    pub generation: u64,
    /// The run's depth in the chain.
    pub depth: u64,
    /// The run whose node triggered this one, when it descends from another.
    pub parent_run_id: Option<WorkflowRunId>,
    /// That node.
    pub parent_node_id: Option<String>,
}

impl EventChain {
    /// The chain a recorded run belongs to.
    #[must_use]
    pub fn of(run: &StoredRunRecord) -> Self {
        Self {
            causal_root_id: run.causal_root_id,
            generation: run.generation,
            depth: run.depth,
            parent_run_id: run.parent_run_id,
            parent_node_id: run.parent_node_id.clone(),
        }
    }
}

/// What one event in the journal's stream says happened.
///
/// The shape is part of the journal's contract with its consumers: an event, once committed, is
/// never rewritten, and a consumer reads it as it was written. Each variant carries the
/// identifiers a consumer needs to act on it without reading anything else, the causal chain among
/// them. Nothing a node produced is copied in: an output, a terminal's text or a model's words stay
/// where they are, and a consumer that needs them reads them under its own authority.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum JournalEventKind {
    /// A causal chain ran out of budget and was paused. It owes one attention item.
    CausalLimit {
        /// The chain.
        causal_root_id: CausalRootId,
        /// Which ceiling was reached.
        reason: String,
    },
    /// A chain's budget was rearmed under an authorised request, which ends the condition that
    /// [`Self::CausalLimit`] raised. A chain that runs out again raises a new one.
    CausalRearmed {
        /// The chain.
        causal_root_id: CausalRootId,
        /// The generation the budget stands on after the rearm.
        generation: u64,
    },
    /// A workflow revision was paused, because one of its own limits was breached or because its
    /// definition was refused at admission. It owes one attention item.
    WorkflowPaused {
        /// The workflow.
        workflow_id: WorkflowId,
        /// The revision that was paused.
        revision: u64,
        /// Which limit was breached, or the refusal, in its own words.
        reason: String,
    },
    /// A paused revision was enabled again, whatever caused the pause, a request for it included.
    /// It ends the condition of the item that a limit or a refusal raised, when one did.
    WorkflowResumed {
        /// The workflow.
        workflow_id: WorkflowId,
        /// The revision that was enabled again.
        revision: u64,
    },
    /// A trigger was accepted: its run, the run's receipts and the chain's reservation were
    /// recorded, and the run will dispatch its first node.
    RunAdmitted {
        /// The run.
        run_id: WorkflowRunId,
        /// The run's workflow.
        workflow_id: WorkflowId,
        /// The run's revision.
        revision: u64,
        /// The identifier of the trigger that started it.
        trigger_event_id: String,
        /// The run's place in its chain.
        chain: EventChain,
    },
    /// A dispatched node's outcome became the journal's record.
    NodeSettled {
        /// The run the node belongs to.
        run_id: WorkflowRunId,
        /// The run's workflow.
        workflow_id: WorkflowId,
        /// The run's revision.
        revision: u64,
        /// The node.
        node_id: String,
        /// The action identifier the journal gave the node when the run was recorded.
        action_id: ActionId,
        /// What the node came to.
        status: NodeStatus,
        /// The event a successful node produces, which is what a derived trigger names.
        produced: Option<String>,
        /// The run's place in its chain.
        chain: EventChain,
    },
    /// A run stopped: it completed, failed, paused or was cancelled.
    RunSettled {
        /// The run.
        run_id: WorkflowRunId,
        /// The run's workflow.
        workflow_id: WorkflowId,
        /// The run's revision.
        revision: u64,
        /// Where it stopped.
        status: WorkflowRunStatus,
        /// The run's place in its chain.
        chain: EventChain,
    },
}

impl JournalEventKind {
    /// The event's type, as the stream's type column holds it.
    #[must_use]
    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::CausalLimit { .. } => ATTENTION_CAUSAL_LIMIT,
            Self::CausalRearmed { .. } => ATTENTION_CAUSAL_REARMED,
            Self::WorkflowPaused { .. } => ATTENTION_WORKFLOW_PAUSED,
            Self::WorkflowResumed { .. } => ATTENTION_WORKFLOW_RESUMED,
            Self::RunAdmitted { .. } => EVENT_RUN_ADMITTED,
            Self::NodeSettled { .. } => EVENT_NODE_SETTLED,
            Self::RunSettled { .. } => EVENT_RUN_SETTLED,
        }
    }
}

/// An event as the stream stores it: what happened, and the envelope every event carries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEvent {
    source: String,
    actor: String,
    content: String,
    event: JournalEventKind,
}

/// One event of the journal's stream, as a consumer reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEvent {
    /// The event's row number: its position in the stream, which never changes, and the position
    /// a consumer records once it has acted on it.
    pub sequence: u64,
    /// When it was committed.
    pub recorded_at_ms: u64,
    /// The subsystem it comes from, [`EVENT_SOURCE`].
    pub source: String,
    /// The verified actor whose action caused it, or [`HOST_ACTOR`] for the host's own
    /// transitions.
    pub actor: String,
    /// Its content class, [`EVENT_CONTENT`].
    pub content: String,
    /// What happened.
    pub kind: JournalEventKind,
}

/// A dispatched node's outcome, as the engine hands it to the journal.
#[derive(Debug, Clone, Copy)]
pub struct NodeSettlement<'a> {
    /// The run.
    pub run_id: WorkflowRunId,
    /// The node.
    pub node_id: &'a str,
    /// What it came to.
    pub status: NodeStatus,
    /// What the action produced, when it succeeded.
    pub output: Option<&'a NodeOutput>,
    /// Why it did not, when it did not.
    pub error: Option<&'a str>,
    /// The event a success produces.
    pub produced: Option<&'a str>,
    /// When the outcome arrived.
    pub at_ms: u64,
}

/// A descendant a chain's exhausted budget refused, kept for the authorised rearm that continues
/// the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Continuation {
    /// The workflow the refused trigger would have run.
    pub workflow_id: WorkflowId,
    /// Its revision.
    pub revision: u64,
    /// The trigger's event identifier, which deduplicates the run the continuation becomes.
    pub event_id: String,
    /// The run whose node produced the trigger.
    pub parent_run_id: WorkflowRunId,
    /// That node.
    pub parent_node_id: String,
}

/// Whether a chain on `generation` is where a rearm that left `leaves` put it. The last
/// generation a counter holds has no next one.
const fn follows(generation: u64, leaves: u64) -> bool {
    leaves != u64::MAX && generation == leaves + 1
}

/// What a rearm came to.
#[derive(Debug)]
pub enum Rearm<T> {
    /// The chain's budget moved to the next generation, and these are the continuations that were
    /// admitted.
    Rearmed {
        /// The generation the chain's budget is on now.
        generation: u64,
        /// What each continuation became, in the order they were refused.
        continued: Vec<T>,
    },
    /// The chain was already on the generation after the one the request named, so an earlier
    /// copy of the request did this and nothing was changed.
    Already {
        /// The generation the chain's budget is on.
        generation: u64,
    },
}

/// A limit one run exceeded, and what the host did about the action it was waiting for.
#[derive(Debug, Clone, Copy)]
pub struct Breach<'a> {
    /// The run.
    pub run_id: WorkflowRunId,
    /// The limit it exceeded, which is why it stops.
    pub reason: &'a str,
    /// The node whose action outlived the limit, when the host was waiting for one.
    pub outlived: Option<Outlived<'a>>,
    /// When the host found the limit exceeded.
    pub at_ms: u64,
}

/// A node whose action outlived a limit, as it settles.
#[derive(Debug, Clone, Copy)]
pub struct Outlived<'a> {
    /// The node.
    pub node_id: &'a str,
    /// Cancelled when its action was asked to stop, unknown when an action of its kind cannot be.
    pub status: NodeStatus,
    /// What the host did, in words.
    pub detail: &'a str,
}

/// The nodes still waiting that depend, directly or through other nodes that have not run, on an
/// outcome that is not known. They wait for review rather than being stopped: whether they should
/// have run is exactly what is not known.
fn awaiting_review(
    definition: &WorkflowDefinition,
    statuses: &HashMap<String, NodeStatus>,
) -> Vec<String> {
    let mut reached: HashSet<&str> = HashSet::new();
    let mut frontier: Vec<&str> = statuses
        .iter()
        .filter(|(_, status)| **status == NodeStatus::Unknown)
        .map(|(node_id, _)| node_id.as_str())
        .collect();
    while let Some(from) = frontier.pop() {
        for edge in definition
            .edges
            .iter()
            .filter(|edge| edge.from_node == from)
        {
            let to = edge.to_node.as_str();
            let unsettled = matches!(
                statuses.get(to),
                Some(NodeStatus::Pending | NodeStatus::Paused)
            );
            if unsettled && reached.insert(to) {
                frontier.push(to);
            }
        }
    }
    let mut waiting: Vec<String> = reached
        .into_iter()
        .filter(|node_id| statuses.get(*node_id) == Some(&NodeStatus::Pending))
        .map(str::to_owned)
        .collect();
    waiting.sort();
    waiting
}

/// What an attention record is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionSubject {
    /// A causal chain whose budget ran out.
    CausalRoot(CausalRootId),
    /// A workflow revision paused because one of its own limits was breached or because its
    /// definition was refused at admission.
    ///
    /// The revision is part of the identity: two revisions of one workflow can be paused for
    /// different reasons, and enabling one must not clear the other's item.
    Workflow {
        /// The workflow.
        workflow_id: WorkflowId,
        /// The revision that was paused.
        revision: u64,
    },
}

impl std::fmt::Display for AttentionSubject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CausalRoot(root) => write!(formatter, "automation.causal_budget.{root}"),
            Self::Workflow {
                workflow_id,
                revision,
            } => write!(formatter, "automation.workflow.{workflow_id}.{revision}"),
        }
    }
}

/// An installed definition together with the operational state the journal keeps beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledDefinition {
    /// The document as it was installed. It never changes.
    pub definition: WorkflowDefinition,
    /// Whether the revision has been enabled.
    pub enabled: bool,
    /// Whether the revision has been paused, by request, by a breached limit or by a refusal of
    /// its definition at admission.
    pub paused: bool,
    /// The grant the caller who installed it was held to, when a paired device installed it.
    ///
    /// A revision a paired device installed is triggered only by runs under that same grant, so a
    /// device cannot subscribe to another grant's events, join that grant's causal chains or learn
    /// about their runs. `None` is a revision the host's owner installed.
    pub installed_under: Option<GrantId>,
}

/// One action a caller submitted, as the journal keys it.
///
/// The actor and the identifier together name the action. The method and the digest of everything
/// it carried are what tell a repeat of it from a different action under a reused identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionKey {
    /// The verified actor that submitted it.
    pub actor_id: String,
    /// The identifier the caller gave it.
    pub action_id: String,
    /// The method it named.
    pub method: String,
    /// The digest of everything it carried.
    pub digest: Vec<u8>,
}

/// What one action came to, as the journal recorded it in the transaction that performed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionRecord {
    /// It was performed, and this is the result it produced, encoded as JSON.
    Done {
        /// The result.
        result: String,
    },
    /// It started this run.
    ///
    /// What the run has come to since is the run's own record, read when the question is asked,
    /// so a repeat is told where the run stands now rather than where it stood when it began.
    Started {
        /// The run it started.
        run_id: WorkflowRunId,
    },
    /// It was refused, under this code.
    Refused {
        /// The stable error code the refusal carried.
        code: String,
        /// What the refusal said.
        detail: String,
    },
}

impl ActionRecord {
    /// The record of an action that produced `result`.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::JsonError`] when the result cannot be encoded.
    pub fn done<T: serde::Serialize>(result: &T) -> Result<Self> {
        Ok(Self::Done {
            result: serde_json::to_string(result)?,
        })
    }
}

/// What a submission of one action came to.
#[derive(Debug)]
pub enum Acted<T> {
    /// This submission performed it, and this is what the effect handed back.
    Performed(T),
    /// An earlier submission of the same action did, and this is what the journal recorded.
    Answered(ActionRecord),
}

/// One submission of an action: its key, and the admission it was accepted under.
///
/// The admission is asked inside the journal's transaction, immediately before the first thing
/// the action writes. A caller whose admission cannot lapse, a test among them, passes one that
/// always answers yes.
#[derive(Clone, Copy)]
pub struct Submitted<'a> {
    /// The action.
    pub key: &'a ActionKey,
    /// Whether the admission the action was accepted under still stands.
    pub admission: &'a (dyn Fn() -> Result<()> + Send + Sync),
    /// The grant the caller holds, when it reached this host as a paired device.
    ///
    /// Such a submission reaches only workflows that act under that grant: a device may not
    /// install, enable, pause or run a workflow under authority it does not hold, which would give
    /// it rights through a workflow that its own grant does not carry. `None` is the host's owner at
    /// this machine, who may act on every workflow.
    pub caller_grant: Option<GrantId>,
    /// Set by the journal when it answers this submission from the record an earlier submission of
    /// the action left, so that the host can tell its caller the answer is a copy.
    pub answered: Option<&'a std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for Submitted<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Submitted")
            .field("key", self.key)
            .finish_non_exhaustive()
    }
}

/// One attention record from the journal's stream, as the attention consumer reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionOutboxRecord {
    /// Whether the record raises a condition or ends one.
    pub ends_condition: bool,
    /// The record's position in the stream.
    ///
    /// It is also the delivery cursor: a redelivery of the same record carries the same sequence,
    /// so an attention state that already consumed it counts nothing twice.
    pub sequence: u64,
    /// What the record is about.
    pub subject: AttentionSubject,
    /// Why the record was written, in the journal's words: the ceiling that was reached, the limit
    /// that was breached or the refusal of the definition, or, for a record that ends a pause,
    /// that the revision was enabled again.
    pub reason: String,
    /// When the record was committed.
    pub created_at_ms: u64,
}

impl AttentionOutboxRecord {
    /// The attention record an event carries, when it carries one.
    #[must_use]
    pub fn of(event: &JournalEvent) -> Option<Self> {
        let (subject, reason, ends_condition) = match &event.kind {
            JournalEventKind::CausalLimit {
                causal_root_id,
                reason,
            } => (
                AttentionSubject::CausalRoot(*causal_root_id),
                reason.clone(),
                false,
            ),
            JournalEventKind::CausalRearmed { causal_root_id, .. } => (
                AttentionSubject::CausalRoot(*causal_root_id),
                "the chain's budget was rearmed".to_owned(),
                true,
            ),
            JournalEventKind::WorkflowPaused {
                workflow_id,
                revision,
                reason,
            } => (
                AttentionSubject::Workflow {
                    workflow_id: *workflow_id,
                    revision: *revision,
                },
                reason.clone(),
                false,
            ),
            JournalEventKind::WorkflowResumed {
                workflow_id,
                revision,
            } => (
                AttentionSubject::Workflow {
                    workflow_id: *workflow_id,
                    revision: *revision,
                },
                "the workflow revision was enabled again".to_owned(),
                true,
            ),
            JournalEventKind::RunAdmitted { .. }
            | JournalEventKind::NodeSettled { .. }
            | JournalEventKind::RunSettled { .. } => {
                return None;
            }
        };
        Some(Self {
            ends_condition,
            sequence: event.sequence,
            subject,
            reason,
            created_at_ms: event.recorded_at_ms,
        })
    }
}

/// The journal's operations, over one connection its caller has locked.
///
/// Every statement this store runs is written once, here. [`WorkflowStore`] decides where the
/// transaction boundaries are; an action's [`Journal`] also carries the admission the action was
/// accepted under, and every write asks it first.
pub struct Journal<'c> {
    conn: &'c Connection,
    admission: Option<&'c (dyn Fn() -> Result<()> + Send + Sync)>,
    admitted: Cell<bool>,
    actor: Option<&'c str>,
}

impl std::fmt::Debug for Journal<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Journal")
            .field("admitted", &self.admitted.get())
            .finish_non_exhaustive()
    }
}

impl<'c> Journal<'c> {
    const fn unguarded(conn: &'c Connection) -> Self {
        Self {
            conn,
            admission: None,
            admitted: Cell::new(false),
            actor: None,
        }
    }

    /// Asks the admission this action was accepted under, once, before its first write.
    ///
    /// Every write below calls this first, which is what makes it impossible for an action to
    /// write anything under an admission that lapsed while it waited for this journal.
    ///
    /// # Errors
    ///
    /// Returns whatever the admission refused with.
    pub fn admit(&self) -> Result<()> {
        if self.admitted.get() {
            return Ok(());
        }
        if let Some(admission) = self.admission {
            admission()?;
        }
        self.admitted.set(true);
        Ok(())
    }

    /// Loads the latest revision of a workflow definition with its operational state.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn latest_definition(
        &self,
        workflow_id: WorkflowId,
    ) -> Result<Option<InstalledDefinition>> {
        let found = self
            .conn
            .query_row(
                "SELECT definition_json, enabled, paused, installed_under FROM workflow_definitions
                 WHERE workflow_id = ?1
                 ORDER BY revision DESC LIMIT 1",
                params![workflow_id.to_string()],
                Self::parse_installed,
            )
            .optional()?;
        found.transpose()
    }

    /// Loads an exact revision of a workflow definition with its operational state.
    ///
    /// The document is what was installed and never changes. Whether it is enabled, and whether
    /// it is paused, are the journal's and are read from their own columns, so an enable or a
    /// pause after installation is what decides whether the revision runs.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn definition(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
    ) -> Result<Option<InstalledDefinition>> {
        let Some(key) = revision_key(revision) else {
            return Ok(None);
        };
        let found = self
            .conn
            .query_row(
                "SELECT definition_json, enabled, paused, installed_under FROM workflow_definitions
                 WHERE workflow_id = ?1 AND revision = ?2",
                params![workflow_id.to_string(), key],
                Self::parse_installed,
            )
            .optional()?;
        found.transpose()
    }

    fn parse_installed(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<InstalledDefinition>> {
        let json: String = row.get(0)?;
        let enabled: i64 = row.get(1)?;
        let paused: i64 = row.get(2)?;
        let installed_under: Option<String> = row.get(3)?;
        let installed_under = installed_under
            .map(|value| parse_stored_uuid(&value).map(GrantId::new))
            .transpose()?;
        Ok(serde_json::from_str(&json)
            .map(|definition| InstalledDefinition {
                definition,
                enabled: enabled != 0,
                paused: paused != 0,
                installed_under,
            })
            .map_err(AutomationError::JsonError))
    }

    /// Installs a workflow definition revision.
    ///
    /// An installed revision is immutable: a second insert of the same number is refused. It
    /// starts disabled and unpaused, because enabling a revision is its own authorised method.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::AlreadyInstalled`] for a revision that exists, and whatever the
    /// admission refused with.
    pub fn save_definition(
        &self,
        definition: &WorkflowDefinition,
        installed_under: Option<GrantId>,
        installed_at_ms: u64,
    ) -> Result<()> {
        let Some(key) = revision_key(definition.revision.get()) else {
            return Err(AutomationError::InvalidArgument(format!(
                "a revision is at most {}",
                i64::MAX
            )));
        };
        self.admit()?;
        let def_json = serde_json::to_string(definition)?;
        // The one place a definition is written, so the rule holds for every writer: the check at
        // install refuses early and says which node, and this is what no caller can go around.
        match without_variables(&def_json) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(AutomationError::InvalidArgument(
                    "a definition that carries environment variables is not stored: a create \
                     node's parameters hold some, or hold them where a name-keyed check does not \
                     look, and a stored definition would keep them"
                        .to_owned(),
                ));
            }
            Err(why) => {
                return Err(AutomationError::InvalidArgument(format!(
                    "a definition that cannot be shown to carry no environment variables is not \
                     stored: {why}"
                )));
            }
        }
        self.conn
            .execute(
                "INSERT INTO workflow_definitions (
                    workflow_id, revision, name, description, definition_json,
                    grant_reference, enabled, paused, installed_at_ms, installed_under
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7, ?8)",
                params![
                    definition.workflow_id.to_string(),
                    key,
                    definition.name,
                    definition.description.as_ref(),
                    def_json,
                    definition.grant_reference.to_string(),
                    stored(installed_at_ms),
                    installed_under.map(|grant| grant.to_string()),
                ],
            )
            .map_err(|e| match e {
                rusqlite::Error::SqliteFailure(err, _)
                    if err.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY =>
                {
                    AutomationError::AlreadyInstalled {
                        workflow_id: definition.workflow_id,
                        revision: definition.revision.get(),
                    }
                }
                other => AutomationError::DatabaseError(other),
            })?;
        self.raise_for_apply_node(definition, installed_at_ms)?;
        Ok(())
    }

    /// The schema version the journal records.
    fn version(&self) -> Result<u32> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// Records that the hold on stored apply nodes has been made.
    fn raise_for_hold(&self) -> Result<()> {
        Ok(self
            .conn
            .pragma_update(None, "user_version", WORKFLOW_HOLD_SCHEMA_VERSION)?)
    }

    /// Records that a rearm ended a chain's item, which a release that does not know the record
    /// cannot read. A journal below the hold's version has the hold made first, in the same
    /// transaction, so that the version always says the hold was made. A journal at this build's
    /// version is left as it is.
    fn raise_for_ending(&self, now_ms: u64) -> Result<()> {
        let found = self.version()?;
        if found >= WORKFLOW_SCHEMA_VERSION {
            return Ok(());
        }
        if found < WORKFLOW_HOLD_SCHEMA_VERSION {
            self.hold_apply_revisions(now_ms)?;
        }
        Ok(self
            .conn
            .pragma_update(None, "user_version", WORKFLOW_SCHEMA_VERSION)?)
    }

    /// Pauses every enabled, unpaused revision that carries an apply node, whichever workflow it
    /// belongs to, and says whether any revision carries one.
    ///
    /// Every revision of a workflow is judged, not only the newest: a derived trigger matches any
    /// enabled, unpaused revision. A disabled revision is left as it is, since nothing dispatches
    /// it before an enable, and so is one already paused. The first enable of a disabled revision
    /// that was never paused is an ordinary enable, and a paired device may make it. A revision
    /// whose stored definition cannot be read is not judged: nothing can dispatch it either.
    fn hold_apply_revisions(&self, now_ms: u64) -> Result<bool> {
        let mut carried = false;
        let mut to_pause = Vec::new();
        {
            let mut statement = self.conn.prepare(
                "SELECT workflow_id, revision, enabled, paused, definition_json
                 FROM workflow_definitions",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (workflow, revision, enabled, paused, text) = row?;
                let Ok(definition) = serde_json::from_str::<WorkflowDefinition>(&text) else {
                    continue;
                };
                if !crate::definition::carries_an_apply_node(&definition) {
                    continue;
                }
                carried = true;
                if enabled != 0 && paused == 0 {
                    to_pause.push((
                        WorkflowId::new(parse_stored_uuid(&workflow)?),
                        u64::try_from(revision).unwrap_or_default(),
                    ));
                }
            }
        }
        for (workflow_id, revision) in to_pause {
            self.pause_workflow_on_breach(
                workflow_id,
                revision,
                &format!(
                    "workflow revision {revision} holds an apply_diff node stored before this \
                     host carried that kind out; the owner at this host enables the revision to \
                     let the node apply"
                ),
                now_ms,
            )?;
        }
        Ok(carried)
    }

    /// After a definition has been stored: a journal still below the hold's version that is
    /// given an apply node is raised, with the hold made on the other revisions first, in the
    /// transaction that stored it. The hold has nothing left to do after an open that made it, and
    /// this is the second place a journal is raised, so no revision can be enabled in a journal
    /// that says the hold was made and did not make it.
    fn raise_for_apply_node(&self, definition: &WorkflowDefinition, now_ms: u64) -> Result<()> {
        if !crate::definition::carries_an_apply_node(definition)
            || self.version()? >= WORKFLOW_HOLD_SCHEMA_VERSION
        {
            return Ok(());
        }
        self.hold_apply_revisions(now_ms)?;
        self.raise_for_hold()
    }

    /// Sets the enabled state of an installed definition revision.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::WorkflowNotFound`] when the revision is not installed.
    pub fn set_enabled(&self, workflow_id: WorkflowId, revision: u64, enabled: bool) -> Result<()> {
        let key = revision_key(revision).ok_or(AutomationError::WorkflowNotFound(workflow_id))?;
        self.admit()?;
        let updated = self.conn.execute(
            "UPDATE workflow_definitions SET enabled = ?1
             WHERE workflow_id = ?2 AND revision = ?3",
            params![i64::from(enabled), workflow_id.to_string(), key],
        )?;
        if updated == 0 {
            return Err(AutomationError::WorkflowNotFound(workflow_id));
        }
        Ok(())
    }

    /// Sets the paused state of an installed definition revision.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::WorkflowNotFound`] when the revision is not installed.
    pub fn set_paused(&self, workflow_id: WorkflowId, revision: u64, paused: bool) -> Result<()> {
        let key = revision_key(revision).ok_or(AutomationError::WorkflowNotFound(workflow_id))?;
        self.admit()?;
        let updated = self.conn.execute(
            "UPDATE workflow_definitions SET paused = ?1
             WHERE workflow_id = ?2 AND revision = ?3",
            params![i64::from(paused), workflow_id.to_string(), key],
        )?;
        if updated == 0 {
            return Err(AutomationError::WorkflowNotFound(workflow_id));
        }
        Ok(())
    }

    /// Clears a pause and records the recovery the attention item it raised is waiting for.
    ///
    /// The item an exceedance raised stays in the inbox, climbing its ladder, until something
    /// says the condition ended. Clearing the pause is that something, and the record is written
    /// with it. A revision that was not paused records nothing.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn resume_workflow(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        now_ms: u64,
    ) -> Result<()> {
        let Some(key) = revision_key(revision) else {
            return Ok(());
        };
        self.admit()?;
        let resumed = self.conn.execute(
            "UPDATE workflow_definitions SET paused = 0
             WHERE workflow_id = ?1 AND revision = ?2 AND paused = 1",
            params![workflow_id.to_string(), key],
        )?;
        if resumed > 0 {
            self.record_event(
                &JournalEventKind::WorkflowResumed {
                    workflow_id,
                    revision,
                },
                now_ms,
            )?;
        }
        Ok(())
    }

    /// Pauses a workflow revision and records the attention item the pause owes, together.
    ///
    /// Section 17 ¶8 asks for both when one of a workflow's own limits is breached, and the same
    /// is done when a derived trigger meets a stored definition that no longer passes admission.
    /// A revision that is already paused records nothing further, so a workflow being hammered
    /// produces one item rather than one per refusal.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn pause_workflow_on_breach(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        reason: &str,
        now_ms: u64,
    ) -> Result<()> {
        let Some(key) = revision_key(revision) else {
            return Ok(());
        };
        self.admit()?;
        let paused = self.conn.execute(
            "UPDATE workflow_definitions SET paused = 1
             WHERE workflow_id = ?1 AND revision = ?2 AND paused = 0",
            params![workflow_id.to_string(), key],
        )?;
        if paused > 0 {
            self.record_event(
                &JournalEventKind::WorkflowPaused {
                    workflow_id,
                    revision,
                    reason: reason.to_owned(),
                },
                now_ms,
            )?;
        }
        Ok(())
    }

    /// Reports whether a workflow revision is currently paused.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn is_paused(&self, workflow_id: WorkflowId, revision: u64) -> Result<bool> {
        let Some(key) = revision_key(revision) else {
            return Ok(false);
        };
        let paused: Option<i64> = self
            .conn
            .query_row(
                "SELECT paused FROM workflow_definitions WHERE workflow_id = ?1 AND revision = ?2",
                params![workflow_id.to_string(), key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(paused.unwrap_or(0) != 0)
    }

    /// Lists the enabled, unpaused revisions whose trigger names `event_type`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn definitions_triggered_by(&self, event_type: &str) -> Result<Vec<InstalledDefinition>> {
        let mut stmt = self.conn.prepare(
            "SELECT definition_json, enabled, paused, installed_under FROM workflow_definitions
             WHERE enabled = 1 AND paused = 0
             ORDER BY workflow_id, revision",
        )?;
        let rows = stmt.query_map([], Self::parse_installed)?;
        let mut matched = Vec::new();
        for row in rows {
            let installed = row??;
            if installed.definition.trigger.event_type == event_type {
                matched.push(installed);
            }
        }
        Ok(matched)
    }

    /// Reports whether this trigger has already been recorded for this revision.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn trigger_is_recorded(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        event_id: &str,
    ) -> Result<bool> {
        let Some(key) = revision_key(revision) else {
            return Ok(false);
        };
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM trigger_dedup
                 WHERE workflow_id = ?1 AND revision = ?2 AND event_id = ?3",
                params![workflow_id.to_string(), key, event_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Retrieves the durable run record the host verifies causal ancestry against.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn run_record(&self, run_id: WorkflowRunId) -> Result<Option<StoredRunRecord>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {RUN_RECORD_COLUMNS} FROM workflow_runs WHERE run_id = ?1"),
                params![run_id.to_string()],
                Self::parse_run_record,
            )
            .optional()?)
    }

    /// Reads one run's summary, as it stands now.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn run_summary(&self, run_id: WorkflowRunId) -> Result<Option<WorkflowRunSummary>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {RUN_SUMMARY_COLUMNS} FROM workflow_runs WHERE run_id = ?1"),
                params![run_id.to_string()],
                Self::parse_run_summary,
            )
            .optional()?)
    }

    /// Lists durable run records sharing a causal root.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn runs_by_root(&self, root_id: CausalRootId) -> Result<Vec<StoredRunRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_RECORD_COLUMNS} FROM workflow_runs WHERE causal_root_id = ?1
             ORDER BY depth ASC"
        ))?;
        let rows = stmt.query_map(params![root_id.to_string()], Self::parse_run_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Reads the grant a run acts under: the one its recorded revision names.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn run_grant(&self, run_id: WorkflowRunId) -> Result<Option<GrantId>> {
        let Some(run) = self.run_record(run_id)? else {
            return Ok(None);
        };
        Ok(self
            .definition(run.workflow_id, run.revision)?
            .map(|installed| installed.definition.grant_reference))
    }

    /// Reads the grant a causal chain belongs to: the one its root run acts under.
    ///
    /// A chain starts from exactly one run with no parent, the run of the external trigger the
    /// host minted the root for, and every other run in it descends from that one.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn chain_grant(&self, root_id: CausalRootId) -> Result<Option<GrantId>> {
        let root_run = self
            .conn
            .query_row(
                "SELECT run_id FROM workflow_runs
                 WHERE causal_root_id = ?1 AND parent_run_id IS NULL",
                params![root_id.to_string()],
                |row| parse_stored_uuid(&row.get::<_, String>(0)?).map(WorkflowRunId::new),
            )
            .optional()?;
        match root_run {
            Some(run_id) => self.run_grant(run_id),
            None => Ok(None),
        }
    }

    /// Counts the runs of every revision of one workflow that stand in `status`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn runs_in(&self, workflow_id: WorkflowId, status: WorkflowRunStatus) -> Result<u64> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM workflow_runs WHERE workflow_id = ?1 AND status = ?2",
            params![workflow_id.to_string(), status.as_str()],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// Counts the runs admitted at or after `since_ms`, host-wide or under one grant.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn admissions_since(&self, since_ms: u64, grant: Option<GrantId>) -> Result<u64> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM run_admissions
             WHERE admitted_at_ms >= ?1 AND (?2 IS NULL OR grant_reference = ?2)",
            params![stored(since_ms), grant.map(|grant| grant.to_string())],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    fn parse_run_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRunRecord> {
        let run_id_str: String = row.get(0)?;
        let wf_id_str: String = row.get(1)?;
        let rev: i64 = row.get(2)?;
        let root_str: String = row.get(3)?;
        let generation: i64 = row.get(4)?;
        let depth: i64 = row.get(5)?;
        let parent_run_str: Option<String> = row.get(6)?;
        let parent_node_id: Option<String> = row.get(7)?;

        Ok(StoredRunRecord {
            run_id: WorkflowRunId::new(parse_stored_uuid(&run_id_str)?),
            workflow_id: WorkflowId::new(parse_stored_uuid(&wf_id_str)?),
            revision: rev as u64,
            causal_root_id: CausalRootId::new(parse_stored_uuid(&root_str)?),
            generation: generation as u64,
            depth: depth as u64,
            parent_run_id: parent_run_str
                .map(|s| parse_stored_uuid(&s).map(WorkflowRunId::new))
                .transpose()?,
            parent_node_id,
        })
    }

    fn parse_run_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRunSummary> {
        let run_id_str: String = row.get(0)?;
        let wf_id_str: String = row.get(1)?;
        let rev: i64 = row.get(2)?;
        let root_str: String = row.get(3)?;
        let depth: i64 = row.get(4)?;
        let status_str: String = row.get(5)?;
        let trigger_id: String = row.get(6)?;
        let started: i64 = row.get(7)?;
        let ended: Option<i64> = row.get(8)?;
        let parent_run: Option<String> = row.get(9)?;
        let parent_node: Option<String> = row.get(10)?;

        Ok(WorkflowRunSummary {
            run_id: WorkflowRunId::new(parse_stored_uuid(&run_id_str)?),
            workflow_id: WorkflowId::new(parse_stored_uuid(&wf_id_str)?),
            revision: U64::new(rev as u64),
            causal_root_id: CausalRootId::new(parse_stored_uuid(&root_str)?),
            depth: U64::new(depth as u64),
            status: WorkflowRunStatus::from_wire(&status_str).unwrap_or(WorkflowRunStatus::Pending),
            parent_run_id: Nullable::from(
                parent_run
                    .map(|value| parse_stored_uuid(&value).map(WorkflowRunId::new))
                    .transpose()?,
            ),
            parent_node_id: Nullable::from(parent_node),
            trigger_event_id: trigger_id,
            started_at_ms: TimestampMs::new(started as u64),
            ended_at_ms: Nullable::from(ended.map(|v| TimestampMs::new(v as u64))),
        })
    }

    /// Commits a trigger, its run, the run's node receipts, the chain's reservation and the
    /// admission the rates count, together.
    ///
    /// Deduplicates by `(workflow_id, definition_revision, event_id)`. A refusal from the budget
    /// writes the exhausted budget and the one attention item it owes, and nothing else. A run
    /// placed to start is recorded running, with its deadline; one placed in the queue is recorded
    /// pending, and its deadline is set when it is claimed. A new root's budget records what the
    /// chain inherits from its host; a descendant's reads the root's.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::DuplicateTrigger`] for a trigger already recorded, the budget's
    /// `CAUSAL_LIMIT` refusal, and whatever the admission refused with.
    #[expect(
        clippy::too_many_arguments,
        reason = "one transaction's worth of facts, each of which the caller decided"
    )]
    pub fn commit_trigger_and_run(
        &self,
        run_id: WorkflowRunId,
        definition: &WorkflowDefinition,
        event_id: &str,
        causal_ctx: &CausalContext,
        now_ms: u64,
        placement: Placement,
        inherited: Inherited,
    ) -> Result<CausalBudget> {
        let wf_id_str = definition.workflow_id.to_string();
        let rev = revision_key(definition.revision.get())
            .ok_or(AutomationError::WorkflowNotFound(definition.workflow_id))?;

        if self.trigger_is_recorded(definition.workflow_id, definition.revision.get(), event_id)? {
            return Err(AutomationError::DuplicateTrigger {
                workflow_id: definition.workflow_id,
                revision: definition.revision.get(),
                event_id: event_id.to_owned(),
            });
        }

        self.admit()?;
        let mut budget = self
            .load_budget(causal_ctx.root_id)?
            .unwrap_or_else(|| CausalBudget::new(causal_ctx.root_id, now_ms, inherited));
        budget.check_generation(causal_ctx.generation)?;
        let was_emitted = budget.attention_emitted;
        if let Err(err) = budget.reserve_run(causal_ctx.depth, now_ms) {
            // The pause, the refusal and the attention record land together.
            self.save_budget(&budget)?;
            if budget.attention_emitted && !was_emitted {
                self.record_exhaustion(causal_ctx.root_id, &err.to_string(), now_ms)?;
            }
            // A descendant the exhausted chain refused is where an authorised rearm continues the
            // chain from, so it is kept with the refusal, under the generation that refused it.
            if let Some(parent) = &causal_ctx.parent {
                self.conn.execute(
                    "INSERT OR IGNORE INTO chain_continuations (
                        causal_root_id, generation, workflow_id, revision, event_id,
                        parent_run_id, parent_node_id, refused_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        causal_ctx.root_id.to_string(),
                        stored(causal_ctx.generation),
                        wf_id_str,
                        rev,
                        event_id,
                        parent.run_id.to_string(),
                        parent.node_id,
                        stored(now_ms),
                    ],
                )?;
            }
            return Err(err);
        }
        self.save_budget(&budget)?;

        let parent_run_id = causal_ctx.parent.as_ref().map(|p| p.run_id.to_string());
        let parent_node_id = causal_ctx.parent.as_ref().map(|p| p.node_id.clone());
        let (status, deadline_ms) = match placement {
            Placement::Start => (
                WorkflowRunStatus::Running,
                now_ms.saturating_add(definition.deadlines.run_deadline_ms.get()),
            ),
            // A run's deadline measures its execution, which has not begun.
            Placement::Queue => (WorkflowRunStatus::Pending, 0),
        };

        self.conn.execute(
            "INSERT INTO workflow_runs (
                run_id, workflow_id, revision, trigger_event_id, causal_root_id, generation,
                depth, parent_run_id, parent_node_id, status, started_at_ms, deadline_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                run_id.to_string(),
                wf_id_str,
                rev,
                event_id,
                causal_ctx.root_id.to_string(),
                stored(causal_ctx.generation),
                stored(causal_ctx.depth),
                parent_run_id,
                parent_node_id,
                status.as_str(),
                stored(now_ms),
                stored(deadline_ms),
            ],
        )?;

        self.conn.execute(
            "INSERT INTO trigger_dedup (workflow_id, revision, event_id, run_id, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![wf_id_str, rev, event_id, run_id.to_string(), stored(now_ms)],
        )?;

        // What the host-wide and per-grant rates count. Kept here rather than in memory, so a
        // restart is not a way past a rate, and written only for a run that was admitted.
        self.conn.execute(
            "DELETE FROM run_admissions WHERE admitted_at_ms < ?1",
            params![stored(
                now_ms.saturating_sub(crate::admission::ADMISSION_WINDOW_MS)
            )],
        )?;
        self.conn.execute(
            "INSERT INTO run_admissions (admitted_at_ms, grant_reference) VALUES (?1, ?2)",
            params![stored(now_ms), definition.grant_reference.to_string()],
        )?;

        for node in &definition.nodes {
            let action_id = ActionId::new(crate::new_uuid());
            self.conn.execute(
                "INSERT INTO node_receipts (
                    run_id, node_id, action_id, causal_parent, status, started_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id.to_string(),
                    node.node_id,
                    action_id.to_string(),
                    parent_node_id,
                    NodeStatus::Pending.as_str(),
                    stored(now_ms),
                ],
            )?;
        }

        self.record_event(
            &JournalEventKind::RunAdmitted {
                run_id,
                workflow_id: definition.workflow_id,
                revision: definition.revision.get(),
                trigger_event_id: event_id.to_owned(),
                chain: EventChain {
                    causal_root_id: causal_ctx.root_id,
                    generation: causal_ctx.generation,
                    depth: causal_ctx.depth,
                    parent_run_id: causal_ctx.parent.as_ref().map(|parent| parent.run_id),
                    parent_node_id: causal_ctx
                        .parent
                        .as_ref()
                        .map(|parent| parent.node_id.clone()),
                },
            },
            now_ms,
        )?;

        Ok(budget)
    }

    /// Rearms a chain's budget under an authorised administrative request, and continues the chain
    /// from where its exhausted budget stopped it.
    ///
    /// `leaves` is the budget generation the request is made to leave. The rearm is a
    /// compare-and-swap on it, which is what makes a repeat a repeat and not a second budget: a
    /// chain already on the generation after `leaves` is answered as having been rearmed and is
    /// not touched, and a chain on any other generation is refused. A chain whose budget has not
    /// run out is refused too, because nothing about it is stopped. The repeat is answered before
    /// the journal's admission is asked, since it has nothing left to admit; each of the three
    /// refusals waits for the admission, so a request whose admission has lapsed is refused for
    /// that and is told none of them. A budget this journal cannot read is a storage error and is
    /// reported before the admission is asked.
    ///
    /// The budget moves to the next generation with fresh counters. Every descendant the budget of
    /// the generation it leaves refused is handed to `continue_with` once, with the new
    /// generation, and is gone from the journal whatever `continue_with` makes of it: a
    /// continuation is single use. A continuation from any earlier generation is discarded
    /// unread. What `continue_with` writes commits with the rearm, and an error from it undoes
    /// both. The rearm also writes the record that ends the chain's attention item, before the
    /// first continuation, and raises the journal's version to the one that says it holds such a
    /// record, in the same transaction.
    ///
    /// # Errors
    ///
    /// Returns whatever the admission refused with, which comes before any refusal that
    /// describes the chain; [`AutomationError::InvalidArgument`] for a root this journal holds no
    /// budget for and for a chain whose budget has not run out,
    /// [`AutomationError::GenerationMismatch`] for a chain on another generation, a storage
    /// error, and whatever `continue_with` returns.
    pub fn rearm_budget<T>(
        &self,
        root_id: CausalRootId,
        leaves: u64,
        now_ms: u64,
        mut continue_with: impl FnMut(&Journal<'_>, &Continuation, u64) -> Result<Option<T>>,
    ) -> Result<Rearm<T>> {
        let held = self.load_budget(root_id)?;
        if let Some(budget) = &held
            && follows(budget.generation, leaves)
        {
            return Ok(Rearm::Already {
                generation: budget.generation,
            });
        }
        // What the journal holds of a chain is said only to a request whose admission still
        // stands, so a refusal that describes the chain waits for it.
        self.admit()?;
        let mut budget = held
            .ok_or_else(|| AutomationError::InvalidArgument("causal root not found".to_owned()))?;
        if budget.generation != leaves {
            return Err(AutomationError::GenerationMismatch {
                root: root_id,
                named: leaves,
                found: budget.generation,
            });
        }
        if !budget.exhausted {
            return Err(AutomationError::InvalidArgument(format!(
                "the budget of chain {root_id} has not run out, so there is nothing to rearm"
            )));
        }
        budget.rearm(now_ms);
        self.save_budget(&budget)?;
        // The record that ends the chain's item comes before any continuation: a continuation
        // that runs the new budget out writes its own `CausalLimit` after it, which opens a fresh
        // item instead of joining the one this ends. The same transaction raises the journal.
        self.record_event(
            &JournalEventKind::CausalRearmed {
                causal_root_id: root_id,
                generation: budget.generation,
            },
            now_ms,
        )?;
        self.raise_for_ending(now_ms)?;
        self.move_waiting_runs(root_id, leaves, &budget)?;
        let continuations = self.continuations(root_id, leaves)?;
        self.conn.execute(
            "DELETE FROM chain_continuations WHERE causal_root_id = ?1",
            params![root_id.to_string()],
        )?;
        let mut continued = Vec::new();
        for continuation in &continuations {
            if let Some(value) = continue_with(self, continuation, budget.generation)? {
                continued.push(value);
            }
        }
        // A continuation the new budget refused would otherwise be kept again, under the new
        // generation, for a later rearm to spend a second time. Nothing but these attempts
        // writes to the chain inside this transaction, so the chain leaves it holding none.
        self.conn.execute(
            "DELETE FROM chain_continuations WHERE causal_root_id = ?1",
            params![root_id.to_string()],
        )?;
        // After the continuations: a resumed run waits as a pending run, which counts toward the
        // limit that a continuation's admission meets.
        self.resume_paused_runs(root_id, leaves, &budget)?;
        Ok(Rearm::Rearmed {
            generation: budget.generation,
            continued,
        })
    }

    /// The runs of a chain that stand on `generation` with `status`, oldest first.
    fn runs_of(
        &self,
        root_id: CausalRootId,
        generation: u64,
        status: WorkflowRunStatus,
    ) -> Result<Vec<StoredRunRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_RECORD_COLUMNS} FROM workflow_runs
             WHERE causal_root_id = ?1 AND generation = ?2 AND status = ?3
             ORDER BY rowid ASC"
        ))?;
        let rows = stmt.query_map(
            params![root_id.to_string(), stored(generation), status.as_str()],
            Self::parse_run_record,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Whether `run` still has a node to run that creates a session, or one the journal cannot
    /// say anything about, while the rearmed `budget` admits no session.
    ///
    /// A node that has not settled counts: one waiting for its turn, one a dispatcher has claimed
    /// and not yet reserved for, and one that a ceiling paused. A run for which this holds would
    /// reserve a session in the new generation, be refused and exhaust the chain again, so the
    /// rearm leaves it where it is. The definition is read only when the budget admits no
    /// session. A run whose definition or node the journal does not hold is left too, because
    /// nothing can decide for it; a definition that cannot be read ends the rearm with the error.
    fn needs_a_session_the_chain_cannot_give(
        &self,
        run: &StoredRunRecord,
        budget: &CausalBudget,
    ) -> Result<bool> {
        if budget.admits_a_session() {
            return Ok(false);
        }
        let Some(installed) = self.definition(run.workflow_id, run.revision)? else {
            return Ok(true);
        };
        let mut stmt = self.conn.prepare(
            "SELECT node_id FROM node_receipts WHERE run_id = ?1 AND status IN (?2, ?3, ?4)",
        )?;
        let unsettled = stmt
            .query_map(
                params![
                    run.run_id.to_string(),
                    NodeStatus::Pending.as_str(),
                    NodeStatus::Running.as_str(),
                    NodeStatus::Paused.as_str(),
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for node_id in unsettled {
            let creates_no_session = installed
                .definition
                .nodes
                .iter()
                .find(|node| node.node_id == node_id)
                .is_some_and(|node| !crate::definition::creates_session(node.action_kind));
            if !creates_no_session {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Moves the runs of the chain that wait for a slot or are running to the generation the
    /// rearm gave the chain, so that their next reservation is met by the new budget. A run for
    /// which [`Self::needs_a_session_the_chain_cannot_give`] holds keeps its generation: the
    /// budget refuses it when it reserves again, and it pauses alone.
    fn move_waiting_runs(
        &self,
        root_id: CausalRootId,
        leaves: u64,
        budget: &CausalBudget,
    ) -> Result<()> {
        for status in [WorkflowRunStatus::Pending, WorkflowRunStatus::Running] {
            for run in self.runs_of(root_id, leaves, status)? {
                if self.needs_a_session_the_chain_cannot_give(&run, budget)? {
                    continue;
                }
                self.conn.execute(
                    "UPDATE workflow_runs SET generation = ?1 WHERE run_id = ?2",
                    params![stored(budget.generation), run.run_id.to_string()],
                )?;
            }
        }
        Ok(())
    }

    /// Whether every node of `run` that a ceiling or the chain's own state paused was paused by a
    /// refusal of this chain's budget, and at least one was.
    fn paused_by_the_chain(&self, run: &StoredRunRecord) -> Result<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT error_json FROM node_receipts WHERE run_id = ?1 AND status = ?2")?;
        let texts = stmt
            .query_map(
                params![run.run_id.to_string(), NodeStatus::Paused.as_str()],
                |row| row.get::<_, Option<String>>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(!texts.is_empty()
            && texts.iter().all(|text| {
                text.as_deref()
                    .is_some_and(|text| crate::error::is_chain_refusal(text, run.causal_root_id))
            }))
    }

    /// Resumes the runs that the chain's ceilings paused at a node, in the generation the rearm
    /// gave the chain: each paused node goes back to pending and the run waits for a slot, to go
    /// on from that node. A run paused for any other reason, or one for which
    /// [`Self::needs_a_session_the_chain_cannot_give`] holds, is left as it is.
    fn resume_paused_runs(
        &self,
        root_id: CausalRootId,
        leaves: u64,
        budget: &CausalBudget,
    ) -> Result<()> {
        for run in self.runs_of(root_id, leaves, WorkflowRunStatus::Paused)? {
            if !self.paused_by_the_chain(&run)?
                || self.needs_a_session_the_chain_cannot_give(&run, budget)?
            {
                continue;
            }
            self.conn.execute(
                "UPDATE node_receipts SET status = ?1, error_json = NULL, ended_at_ms = NULL
                 WHERE run_id = ?2 AND status = ?3",
                params![
                    NodeStatus::Pending.as_str(),
                    run.run_id.to_string(),
                    NodeStatus::Paused.as_str(),
                ],
            )?;
            // A waiting run has no deadline yet: the one that starts it sets a fresh one.
            self.conn.execute(
                "UPDATE workflow_runs
                 SET status = ?1, generation = ?2, ended_at_ms = NULL, deadline_ms = 0
                 WHERE run_id = ?3",
                params![
                    WorkflowRunStatus::Pending.as_str(),
                    stored(budget.generation),
                    run.run_id.to_string(),
                ],
            )?;
        }
        Ok(())
    }

    /// The generation a chain stands on when it stands on the one after `leaves`, which is where a
    /// rearm that left `leaves` put it, and none when it stands anywhere else or holds no budget.
    fn rearmed_after(&self, root_id: CausalRootId, leaves: u64) -> Result<Option<u64>> {
        Ok(self
            .load_budget(root_id)?
            .map(|budget| budget.generation)
            .filter(|generation| follows(*generation, leaves)))
    }

    /// Refuses a trigger that belongs to another generation of its chain's budget than the one the
    /// chain stands on, and writes nothing.
    ///
    /// A chain this journal holds no budget for yet has no generation for the trigger to differ
    /// from: the first trigger of a chain is decided where its budget is made.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::StaleCausalGeneration`] for a trigger from another generation,
    /// and a storage error when the budget cannot be read.
    pub(crate) fn check_chain_generation(&self, causal_ctx: &CausalContext) -> Result<()> {
        match self.load_budget(causal_ctx.root_id)? {
            Some(budget) => budget.check_generation(causal_ctx.generation),
            None => Ok(()),
        }
    }

    fn load_budget(&self, root_id: CausalRootId) -> Result<Option<CausalBudget>> {
        let found = self
            .conn
            .query_row(
                "SELECT generation, depth, max_depth, total_runs, max_runs, total_actions,
                        max_actions, created_sessions, max_sessions, started_at_ms,
                        max_lifetime_ms, paused, exhausted, attention_emitted, rearmed_at_ms,
                        managed_spend, max_managed_spend, base_depth
                 FROM causal_budgets WHERE causal_root_id = ?1",
                params![root_id.to_string()],
                |row| {
                    Ok(CausalBudget {
                        causal_root_id: root_id,
                        generation: row.get::<_, i64>(0)? as u64,
                        depth: row.get::<_, i64>(1)? as u64,
                        max_depth: row.get::<_, i64>(2)? as u64,
                        total_runs: row.get::<_, i64>(3)? as u64,
                        max_runs: row.get::<_, i64>(4)? as u64,
                        total_actions: row.get::<_, i64>(5)? as u64,
                        max_actions: row.get::<_, i64>(6)? as u64,
                        created_sessions: row.get::<_, i64>(7)? as u64,
                        max_sessions: row.get::<_, i64>(8)? as u64,
                        started_at_ms: row.get::<_, i64>(9)? as u64,
                        max_lifetime_ms: row.get::<_, i64>(10)? as u64,
                        paused: row.get::<_, i64>(11)? != 0,
                        exhausted: row.get::<_, i64>(12)? != 0,
                        attention_emitted: row.get::<_, i64>(13)? != 0,
                        rearmed_at_ms: row.get::<_, Option<i64>>(14)?.map(|v| v as u64),
                        managed_spend: row.get::<_, i64>(15)? as u64,
                        max_managed_spend: row.get::<_, i64>(16)? as u64,
                        base_depth: row.get::<_, i64>(17)? as u64,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    fn save_budget(&self, budget: &CausalBudget) -> Result<()> {
        self.conn.execute(
            "INSERT INTO causal_budgets (
                causal_root_id, generation, depth, max_depth, total_runs, max_runs,
                total_actions, max_actions, created_sessions, max_sessions,
                started_at_ms, max_lifetime_ms, paused, exhausted,
                attention_emitted, rearmed_at_ms, managed_spend, max_managed_spend, base_depth
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                      ?18, ?19)
            ON CONFLICT(causal_root_id) DO UPDATE SET
                generation = excluded.generation,
                depth = excluded.depth,
                total_runs = excluded.total_runs,
                total_actions = excluded.total_actions,
                created_sessions = excluded.created_sessions,
                started_at_ms = excluded.started_at_ms,
                paused = excluded.paused,
                exhausted = excluded.exhausted,
                attention_emitted = excluded.attention_emitted,
                rearmed_at_ms = excluded.rearmed_at_ms,
                managed_spend = excluded.managed_spend,
                base_depth = excluded.base_depth",
            params![
                budget.causal_root_id.to_string(),
                stored(budget.generation),
                stored(budget.depth),
                stored(budget.max_depth),
                stored(budget.total_runs),
                stored(budget.max_runs),
                stored(budget.total_actions),
                stored(budget.max_actions),
                stored(budget.created_sessions),
                stored(budget.max_sessions),
                stored(budget.started_at_ms),
                stored(budget.max_lifetime_ms),
                i64::from(budget.paused),
                i64::from(budget.exhausted),
                i64::from(budget.attention_emitted),
                budget.rearmed_at_ms.map(stored),
                stored(budget.managed_spend),
                stored(budget.max_managed_spend),
                stored(budget.base_depth),
            ],
        )?;
        Ok(())
    }

    /// Runs one reservation against the durable budget.
    ///
    /// The load, the ceiling check, the reservation and any exhaustion are written together, so
    /// two concurrent dispatches cannot both read the last free action and both take it.
    fn reserve_in_budget(
        &self,
        root_id: CausalRootId,
        generation: u64,
        now_ms: u64,
        reserve: impl FnOnce(&mut CausalBudget) -> Result<()>,
    ) -> Result<()> {
        // A chain's budget is written with its root run, so a reservation for a chain this journal
        // holds no budget for is not one it can decide.
        let mut budget = self.load_budget(root_id)?.ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "this journal holds no budget for causal root {root_id}"
            ))
        })?;
        budget.check_generation(generation)?;
        let was_emitted = budget.attention_emitted;
        let outcome = reserve(&mut budget);
        self.save_budget(&budget)?;
        if let Err(err) = &outcome
            && budget.attention_emitted
            && !was_emitted
        {
            self.record_exhaustion(root_id, &err.to_string(), now_ms)?;
        }
        outcome
    }

    /// Records the one attention item an exhausted chain owes.
    ///
    /// The caller has already flipped the budget's `attention_emitted` flag inside the same
    /// transaction, so a chain that stays exhausted never queues a second item.
    fn record_exhaustion(&self, root_id: CausalRootId, reason: &str, now_ms: u64) -> Result<()> {
        self.record_event(
            &JournalEventKind::CausalLimit {
                causal_root_id: root_id,
                reason: reason.to_owned(),
            },
            now_ms,
        )?;
        Ok(())
    }

    /// The generation a run stands on, as its row says.
    fn run_generation(&self, run_id: WorkflowRunId) -> Result<u64> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT generation FROM workflow_runs WHERE run_id = ?1",
                params![run_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        found
            .map(|generation| u64::try_from(generation).unwrap_or_default())
            .ok_or_else(|| {
                AutomationError::InvalidArgument(format!("run {run_id} is not recorded"))
            })
    }

    /// Pauses the node a refusal stopped and its run, and records that the run paused.
    ///
    /// A node or a run that was cancelled keeps its cancellation.
    fn pause_refused_node(
        &self,
        run_id: WorkflowRunId,
        node_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE node_receipts SET status = ?1, error_json = ?2, ended_at_ms = ?3
             WHERE run_id = ?4 AND node_id = ?5 AND status IN (?6, ?7)",
            params![
                NodeStatus::Paused.as_str(),
                reason,
                stored(now_ms),
                run_id.to_string(),
                node_id,
                NodeStatus::Pending.as_str(),
                NodeStatus::Running.as_str(),
            ],
        )?;
        let paused = self.conn.execute(
            "UPDATE workflow_runs SET status = ?1, ended_at_ms = ?2
             WHERE run_id = ?3 AND status <> ?4",
            params![
                WorkflowRunStatus::Paused.as_str(),
                stored(now_ms),
                run_id.to_string(),
                WorkflowRunStatus::Cancelled.as_str(),
            ],
        )?;
        if paused > 0 {
            self.record_run_settled(run_id, WorkflowRunStatus::Paused, now_ms)?;
        }
        Ok(())
    }

    /// Commits one event to the journal's stream, inside the caller's transaction.
    ///
    /// Returns the event's position in the stream.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn record_event(&self, kind: &JournalEventKind, now_ms: u64) -> Result<u64> {
        let stored_event = StoredEvent {
            source: EVENT_SOURCE.to_owned(),
            actor: self.actor.unwrap_or(HOST_ACTOR).to_owned(),
            content: EVENT_CONTENT.to_owned(),
            event: kind.clone(),
        };
        self.conn.execute(
            "INSERT INTO outbox_events (event_type, payload_json, created_at_ms)
             VALUES (?1, ?2, ?3)",
            params![
                kind.event_type(),
                serde_json::to_string(&stored_event)?,
                stored(now_ms)
            ],
        )?;
        Ok(u64::try_from(self.conn.last_insert_rowid()).unwrap_or_default())
    }

    /// Reads the events after `position` whose type is one of `event_types`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read, and a refusal naming the row when one
    /// cannot be understood.
    pub fn events_after(
        &self,
        position: u64,
        event_types: &[&str],
        limit: usize,
    ) -> Result<Vec<JournalEvent>> {
        if event_types.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; event_types.len()].join(", ");
        let mut stmt = self.conn.prepare(&format!(
            "SELECT outbox_id, payload_json, created_at_ms FROM outbox_events
             WHERE outbox_id > ? AND event_type IN ({placeholders})
             ORDER BY outbox_id ASC LIMIT ?"
        ))?;
        let mut values: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Integer(stored(position))];
        values.extend(
            event_types
                .iter()
                .map(|kind| rusqlite::types::Value::Text((*kind).to_owned())),
        );
        values.push(rusqlite::types::Value::Integer(
            i64::try_from(limit).unwrap_or(i64::MAX),
        ));
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (sequence, payload, recorded_at_ms) = row?;
            let stored_event: StoredEvent = serde_json::from_str(&payload).map_err(|error| {
                AutomationError::InvalidArgument(format!(
                    "event {sequence} of the workflow journal cannot be read: {error}"
                ))
            })?;
            events.push(JournalEvent {
                sequence: sequence as u64,
                recorded_at_ms: recorded_at_ms as u64,
                source: stored_event.source,
                actor: stored_event.actor,
                content: stored_event.content,
                kind: stored_event.event,
            });
        }
        Ok(events)
    }

    /// Registers a consumer of the event types it reads, if it is not registered already.
    ///
    /// A new consumer starts before the oldest event the journal still holds, so it reads every
    /// retained event of its types. Returns the consumer's position.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn register_consumer(
        &self,
        consumer: &str,
        event_types: &[&str],
        now_ms: u64,
    ) -> Result<u64> {
        self.conn.execute(
            "INSERT OR IGNORE INTO event_consumers (consumer, position, registered_at_ms)
             VALUES (?1, 0, ?2)",
            params![consumer, stored(now_ms)],
        )?;
        for event_type in event_types {
            self.conn.execute(
                "INSERT OR IGNORE INTO event_subscriptions (consumer, event_type)
                 VALUES (?1, ?2)",
                params![consumer, event_type],
            )?;
        }
        Ok(self.consumer_position(consumer)?.unwrap_or_default())
    }

    /// Returns where a registered consumer has read to.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn consumer_position(&self, consumer: &str) -> Result<Option<u64>> {
        let position: Option<i64> = self
            .conn
            .query_row(
                "SELECT position FROM event_consumers WHERE consumer = ?1",
                params![consumer],
                |row| row.get(0),
            )
            .optional()?;
        Ok(position.map(|position| position as u64))
    }

    /// Records that a consumer has acted on every event up to `position`.
    ///
    /// A position only moves forward: an acknowledgement that arrives late cannot make a consumer
    /// read again what it already acted on.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written, and a refusal for a consumer that
    /// never registered.
    pub fn advance_consumer(&self, consumer: &str, position: u64) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE event_consumers SET position = MAX(position, ?2) WHERE consumer = ?1",
            params![consumer, stored(position)],
        )?;
        if updated == 0 {
            return Err(AutomationError::InvalidArgument(format!(
                "{consumer} is not a registered consumer of this journal's events"
            )));
        }
        Ok(())
    }

    /// Settles a dispatched node's outcome and commits the event that says so, together.
    ///
    /// Only a node that is still running is settled. A node cancelled while its action ran keeps
    /// its cancellation: the host stopped asking, and an answer that arrived afterwards does not
    /// make the run one that completed. Returns whether the outcome was written.
    fn settle_node(&self, settlement: &NodeSettlement<'_>) -> Result<bool> {
        let output = settlement.output.map(serde_json::to_string).transpose()?;
        let settled = self.conn.execute(
            "UPDATE node_receipts SET status = ?1, output_json = ?2, error_json = ?3,
                    ended_at_ms = ?4
             WHERE run_id = ?5 AND node_id = ?6 AND status = ?7",
            params![
                settlement.status.as_str(),
                output,
                settlement.error,
                stored(settlement.at_ms),
                settlement.run_id.to_string(),
                settlement.node_id,
                NodeStatus::Running.as_str(),
            ],
        )?;
        if settled == 0 {
            return Ok(false);
        }
        let run = self.run_record(settlement.run_id)?.ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "node {} names run {}, which is not in the journal",
                settlement.node_id, settlement.run_id
            ))
        })?;
        let action_id: String = self.conn.query_row(
            "SELECT action_id FROM node_receipts WHERE run_id = ?1 AND node_id = ?2",
            params![settlement.run_id.to_string(), settlement.node_id],
            |row| row.get(0),
        )?;
        self.record_event(
            &JournalEventKind::NodeSettled {
                run_id: run.run_id,
                workflow_id: run.workflow_id,
                revision: run.revision,
                node_id: settlement.node_id.to_owned(),
                action_id: ActionId::new(parse_stored_uuid(&action_id)?),
                status: settlement.status,
                produced: settlement.produced.map(str::to_owned),
                chain: EventChain::of(&run),
            },
            settlement.at_ms,
        )?;
        Ok(true)
    }

    /// Reads the descendants one generation of a chain's budget refused, oldest first.
    fn continuations(&self, root_id: CausalRootId, generation: u64) -> Result<Vec<Continuation>> {
        let mut stmt = self.conn.prepare(
            "SELECT workflow_id, revision, event_id, parent_run_id, parent_node_id
             FROM chain_continuations WHERE causal_root_id = ?1 AND generation = ?2
             ORDER BY refused_at_ms, rowid",
        )?;
        let rows = stmt.query_map(params![root_id.to_string(), stored(generation)], |row| {
            Ok(Continuation {
                workflow_id: WorkflowId::new(parse_stored_uuid(&row.get::<_, String>(0)?)?),
                revision: u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
                event_id: row.get(2)?,
                parent_run_id: WorkflowRunId::new(parse_stored_uuid(&row.get::<_, String>(3)?)?),
                parent_node_id: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Reads where every node of one run stands.
    fn node_statuses(&self, run_id: WorkflowRunId) -> Result<HashMap<String, NodeStatus>> {
        let mut stmt = self
            .conn
            .prepare("SELECT node_id, status FROM node_receipts WHERE run_id = ?1")?;
        let rows = stmt.query_map(params![run_id.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut statuses = HashMap::new();
        for row in rows {
            let (node_id, status) = row?;
            let status = NodeStatus::from_wire(&status).ok_or_else(|| {
                AutomationError::InvalidArgument(format!(
                    "node {node_id} of run {run_id} holds a status this build does not know: \
                     {status}"
                ))
            })?;
            statuses.insert(node_id, status);
        }
        Ok(statuses)
    }

    /// Stops a run: every node still waiting or running is cancelled, and so is the run.
    ///
    /// A node that already settled keeps what it settled with, and a run that already finished is
    /// not reopened as a cancelled one.
    fn cancel_run(&self, run_id: WorkflowRunId, reason: &str, now_ms: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE node_receipts SET status = ?1, error_json = ?2, ended_at_ms = ?3
             WHERE run_id = ?4 AND status IN (?5, ?6)",
            params![
                NodeStatus::Cancelled.as_str(),
                reason,
                stored(now_ms),
                run_id.to_string(),
                NodeStatus::Pending.as_str(),
                NodeStatus::Running.as_str(),
            ],
        )?;
        let cancelled = self.conn.execute(
            "UPDATE workflow_runs SET status = ?1, ended_at_ms = ?2
             WHERE run_id = ?3 AND status IN (?4, ?5, ?6)",
            params![
                WorkflowRunStatus::Cancelled.as_str(),
                stored(now_ms),
                run_id.to_string(),
                WorkflowRunStatus::Pending.as_str(),
                WorkflowRunStatus::Running.as_str(),
                WorkflowRunStatus::Paused.as_str(),
            ],
        )?;
        if cancelled > 0 {
            self.record_run_settled(run_id, WorkflowRunStatus::Cancelled, now_ms)?;
        }
        Ok(())
    }

    /// Commits the event a run's new status owes, for a run whose status just changed.
    fn record_run_settled(
        &self,
        run_id: WorkflowRunId,
        status: WorkflowRunStatus,
        now_ms: u64,
    ) -> Result<()> {
        let Some(run) = self.run_record(run_id)? else {
            return Ok(());
        };
        self.record_event(
            &JournalEventKind::RunSettled {
                run_id,
                workflow_id: run.workflow_id,
                revision: run.revision,
                status,
                chain: EventChain::of(&run),
            },
            now_ms,
        )?;
        Ok(())
    }

    /// Reads what the journal recorded about one action, when it recorded anything.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::ActionIdentifierReused`] when the identifier was spent on a
    /// different method or a different payload: that is another action under a reused identifier,
    /// and it is refused rather than answered with somebody else's result.
    pub fn action_record(&self, key: &ActionKey) -> Result<Option<ActionRecord>> {
        type Row = (
            String,
            Vec<u8>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let held: Option<Row> = self
            .conn
            .query_row(
                "SELECT method, payload_digest, result_json, run_id, error_code, error_detail
                 FROM action_records WHERE actor_id = ?1 AND action_id = ?2",
                params![key.actor_id, key.action_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((method, digest, result, run_id, code, detail)) = held else {
            return Ok(None);
        };
        if method != key.method || digest != key.digest {
            return Err(AutomationError::ActionIdentifierReused {
                action_id: key.action_id.clone(),
            });
        }
        let record = match (result, run_id, code) {
            (Some(result), None, None) => ActionRecord::Done { result },
            (None, Some(run_id), None) => ActionRecord::Started {
                run_id: WorkflowRunId::new(parse_stored_uuid(&run_id)?),
            },
            (None, None, Some(code)) => ActionRecord::Refused {
                code,
                detail: detail.unwrap_or_default(),
            },
            _ => {
                return Err(AutomationError::RecordUnreadable {
                    detail: format!(
                        "the record of action {} says more than one thing about how it ended",
                        key.action_id
                    ),
                });
            }
        };
        Ok(Some(record))
    }

    /// Writes what one action came to.
    fn record_action(&self, key: &ActionKey, record: &ActionRecord, now_ms: u64) -> Result<()> {
        let (result, run_id, code, detail) = match record {
            ActionRecord::Done { result } => (Some(result.as_str()), None, None, None),
            ActionRecord::Started { run_id } => (None, Some(run_id.to_string()), None, None),
            ActionRecord::Refused { code, detail } => {
                (None, None, Some(code.as_str()), Some(detail.as_str()))
            }
        };
        self.conn.execute(
            "INSERT INTO action_records (
                actor_id, action_id, method, payload_digest, result_json, run_id, error_code,
                error_detail, recorded_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                key.actor_id,
                key.action_id,
                key.method,
                key.digest,
                result,
                run_id,
                code,
                detail,
                stored(now_ms),
            ],
        )?;
        Ok(())
    }
}

/// The persistent workflow journal.
pub struct WorkflowStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    /// Advanced each time a statement run through [`Self::lock`] changed a row, however the
    /// transaction around it ended: [`Self::changes`] hands out its receiver.
    changed: tokio::sync::watch::Sender<u64>,
}

/// The journal's connection while a caller holds it.
///
/// Dropping it, which is after any transaction opened on it has ended, advances the store's change
/// counter when a statement run meanwhile changed a row. SQLite counts the rows of a statement that
/// completed and does not take them back when the transaction is rolled back, so a pass that
/// failed after writing counts too: a reader of the counter must not take its own wake-up for news.
struct Locked<'a> {
    connection: MutexGuard<'a, Connection>,
    changed: &'a tokio::sync::watch::Sender<u64>,
    changes_before: u64,
}

impl std::ops::Deref for Locked<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        if self.connection.total_changes() > self.changes_before {
            self.changed.send_modify(|version| *version += 1);
        }
    }
}

impl std::fmt::Debug for WorkflowStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowStore")
            .field("path", &self.path)
            .finish()
    }
}

/// A stored definition with the environment variables of its create nodes emptied, or `None` when
/// it holds none and nothing else in it needs to change.
///
/// A node's parameters are a JSON document kept as text inside the definition's own document, so
/// both are read. Nothing but the variables changes: every other field of the definition and of
/// the parameters is the value it was. Parameters that name a field twice are read as the last
/// copy says, which is what a reader that keeps one value for a name reads, and are written back
/// with one copy of each name, so no earlier copy of the variables stays in the text. A definition
/// that is not a document with a list of nodes, or a create node whose parameters are not a
/// document, cannot be shown to hold no variables, and the reason is returned. The reason names no
/// value.
fn without_variables(stored: &str) -> std::result::Result<Option<String>, String> {
    use serde_json::Value;

    use crate::definition::{Reading, read_parameters};

    let mut definition: Value = serde_json::from_str(stored)
        .map_err(|error| format!("it is not a JSON document ({error})"))?;
    let nodes = definition
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "it has no list of nodes".to_owned())?;
    let mut changed = false;
    for node in nodes {
        if node.get("action_kind").and_then(Value::as_str)
            != Some(WorkflowActionKind::CreateSession.as_str())
        {
            continue;
        }
        let text = node
            .get("action_params")
            .and_then(Value::as_str)
            .ok_or_else(|| "a create node's parameters are not text".to_owned())?;
        let (mut params, repeated) = match read_parameters(text) {
            Reading::Document(params) => (params, false),
            Reading::Repeats => (
                serde_json::from_str::<Value>(text).map_err(|error| {
                    format!("a create node's parameters are not a JSON document ({error})")
                })?,
                true,
            ),
            Reading::NotJson(error) => {
                return Err(format!(
                    "a create node's parameters are not a JSON document ({error})"
                ));
            }
        };
        // The values of the fields as an array: a derived decoder reads that form as well as an
        // object, so an earlier build installed it, and it holds the variables by position and not
        // by name. It comes forward as the object the same decoder reads as the same parameters,
        // so the check that looks for the field by name sees it.
        if params.is_array() {
            let emptied = match serde_json::from_value::<kr_protocol::session::SessionCreateParams>(
                params.clone(),
            ) {
                Ok(mut decoded) => {
                    decoded.environment_snapshot.clear();
                    serde_json::to_string(&decoded).map_err(|_| {
                        "a create node's parameters cannot be written again".to_owned()
                    })?
                }
                // Parameters this build cannot read as a session's, for want of a field a later
                // build declared. Its variables are in a position all the same, and the node is
                // kept as the array it is with that position emptied: nothing can run it, and
                // nothing can show it to hold none otherwise.
                Err(_) => {
                    let Some(list) = params
                        .as_array_mut()
                        .and_then(|fields| fields.get_mut(ENVIRONMENT_SNAPSHOT_POSITION))
                    else {
                        return Err(
                            "a create node's parameters are an array with no place for variables"
                                .to_owned(),
                        );
                    };
                    // Already emptied, by an earlier pass: nothing more to take out.
                    if list.as_array().is_some_and(Vec::is_empty) {
                        continue;
                    }
                    *list = Value::Array(Vec::new());
                    params.to_string()
                }
            };
            node["action_params"] = Value::String(emptied);
            changed = true;
            continue;
        }
        let object = params
            .as_object_mut()
            .ok_or_else(|| "a create node's parameters are not an object".to_owned())?;
        let carries = object
            .get("environment_snapshot")
            .is_some_and(|variables| !variables.as_array().is_some_and(Vec::is_empty));
        if !carries && !repeated {
            continue;
        }
        if carries {
            object.insert("environment_snapshot".to_owned(), Value::Array(Vec::new()));
        }
        node["action_params"] = Value::String(params.to_string());
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(definition.to_string()))
}

impl WorkflowStore {
    /// Whether the workflow journal in `state_dir` holds a record of the actor's action, whatever
    /// the action did.
    ///
    /// It is asked through a connection of its own and takes nothing the module holds, so it waits
    /// for no work the module is doing. A journal that is not there holds none.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the journal cannot be read.
    pub fn holds_action(
        state_dir: impl AsRef<Path>,
        actor_id: &str,
        action_id: &str,
    ) -> Result<bool> {
        Ok(kr_flush::release::holds_a_row(
            &state_dir.as_ref().join(WORKFLOW_DB_NAME),
            "SELECT 1 FROM action_records WHERE actor_id = ?1 AND action_id = ?2",
            params![actor_id, action_id],
        )?)
    }

    /// Opens the workflow journal in the environment's state directory.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the journal cannot be opened, and a refusal naming the
    /// version when it was written to a schema this build does not read.
    pub fn open(state_dir: impl AsRef<Path>) -> Result<Self> {
        let path = state_dir.as_ref().join(WORKFLOW_DB_NAME);
        let conn = kr_flush::release::open_connection(&path, None)?;
        let store = Self::around(conn, path);
        store.init_schema()?;
        Ok(store)
    }

    /// Opens an in-memory workflow journal for tests.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the schema cannot be created.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self::around(conn, PathBuf::from(":memory:"));
        store.init_schema()?;
        Ok(store)
    }

    fn around(connection: Connection, path: PathBuf) -> Self {
        Self {
            conn: Mutex::new(connection),
            path,
            changed: tokio::sync::watch::channel(0).0,
        }
    }

    /// Hands out a receiver that sees each change to the journal's rows after it was made.
    ///
    /// Every statement the store runs goes through its one lock on the connection, so a write by
    /// an action, a transaction or a single statement is all seen, and a statement that wrote
    /// nothing (a registration that was already made) is not. A reader marks the receiver as seen
    /// before it reads the journal, so a change made while it reads is not lost.
    #[must_use]
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn lock(&self) -> Locked<'_> {
        let connection = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Locked {
            changes_before: connection.total_changes(),
            connection,
            changed: &self.changed,
        }
    }

    /// Runs `body` over the journal outside any transaction.
    fn read<T>(&self, body: impl FnOnce(&Journal<'_>) -> Result<T>) -> Result<T> {
        let conn = self.lock();
        body(&Journal::unguarded(&conn))
    }

    /// Runs `body` inside one immediate transaction, committing only when it succeeds.
    ///
    /// `Immediate`, so the write lock is taken before the first read: every read-then-write here
    /// decides on what it read, and a second writer must not change it in between.
    fn write<T>(&self, body: impl FnOnce(&Journal<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let value = body(&Journal::unguarded(&tx))?;
        tx.commit()?;
        Ok(value)
    }

    /// Brings a journal at version 6 forward to this build's version.
    ///
    /// An earlier build stored a create node's parameters exactly as installed, and the
    /// parameters of `session.create` carry the environment variables of whoever asked for the
    /// session: a credential among them would stay in the journal for as long as the revision
    /// does. Every stored revision, disabled and old ones included, comes forward with the
    /// variables of its create nodes emptied. The rest of each definition is read as before, and
    /// nothing else in the journal holds a definition's content: a run, a receipt and the record
    /// of an action name a revision and never carry it.
    ///
    /// The old bytes outlive an update of a row, in free pages and in the write-ahead log, so the
    /// rewrite is followed by `VACUUM`, which builds the file again from the rows it holds, and by
    /// a truncating checkpoint, which empties the log. Only then does the version move, and it
    /// moves in a transaction that first looks at every definition again, so a variable written
    /// meanwhile by a writer that refused none stops the open instead of staying behind a version
    /// that says it is gone. A run that stops part way is made again from the start; the step is
    /// idempotent. A `VACUUM` that cannot finish, a log or a file another connection keeps from
    /// being taken in, a definition that cannot be read and a variable written meanwhile stop the
    /// open with the cause and what to do about it: keeping the variables on disk is the worse
    /// outcome.
    ///
    /// Nothing else writes the journal while this runs: a daemon takes its environment's lock
    /// before it opens the journal, and the commands that open it hold the same lock.
    ///
    /// This goes in the first release after every install has opened its journal at version 7:
    /// nothing earlier is installed anywhere it has to be read from again. Then `init_schema`
    /// refuses version 6 as it refuses every other version it does not read.
    fn bring_forward(&self) -> Result<()> {
        self.bring_forward_compacting(|connection| connection.execute_batch("VACUUM"))
    }

    /// The step of [`Self::bring_forward`], with the compaction it runs after the rewrite given.
    fn bring_forward_compacting(
        &self,
        compact: impl FnOnce(&Connection) -> rusqlite::Result<()>,
    ) -> Result<()> {
        let mut conn = self.lock();
        // The version is read and the keys are listed under the write lock the rewrite takes, so
        // a revision written between the two cannot be missed.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| self.not_brought_forward(error))?;
        let found: u32 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|error| self.not_brought_forward(error))?;
        let empty: bool = tx
            .query_row(
                "SELECT COUNT(*) = 0 FROM sqlite_master WHERE type = 'table'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| self.not_brought_forward(error))?;
        if empty || found != SCHEMA_WITH_VARIABLES {
            return Ok(());
        }
        self.scrub_definitions(&tx)?;
        tx.commit()
            .map_err(|error| self.not_brought_forward(error))?;
        compact(&conn).map_err(|error| self.not_compacted(&error))?;
        let blocked: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|error| self.not_compacted(&error))?;
        if blocked != 0 {
            return Err(AutomationError::InvalidArgument(format!(
                "the workflow journal at {} was rewritten without the environment variables its \
                 definitions carried, but its write-ahead log still holds the old copies: it \
                 could not be taken in while another connection uses the journal. Stop whatever \
                 else has it open, then start the daemon again",
                self.path.display()
            )));
        }
        // The version moves with the last look, in one transaction: what is found now is what the
        // version says is there.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| self.not_brought_forward(error))?;
        if self.scrub_definitions(&tx)? != 0 {
            return Err(AutomationError::InvalidArgument(format!(
                "the workflow journal at {} was written to, by something that does not refuse \
                 environment variables, while the journal was being brought forward, and a \
                 definition came to need the rewrite again. Stop whatever else has it open, then \
                 start the daemon again",
                self.path.display()
            )));
        }
        // The base, not the highest: a journal brought forward from version 6 has not been
        // through the hold on its stored apply nodes, and the open that follows makes it.
        tx.pragma_update(None, "user_version", WORKFLOW_BASE_SCHEMA_VERSION)
            .map_err(|error| self.not_brought_forward(error))?;
        tx.commit()
            .map_err(|error| self.not_brought_forward(error))?;
        Ok(())
    }

    /// Rewrites every stored definition that carries environment variables without them, and
    /// says how many it rewrote.
    fn scrub_definitions(&self, tx: &Connection) -> Result<usize> {
        let unreadable = |workflow: &str, revision: i64, why: &str| {
            AutomationError::InvalidArgument(format!(
                "the workflow journal at {} holds a definition (workflow {workflow}, revision \
                 {revision}) that cannot be shown to carry no environment variables, so it is \
                 not brought forward: {why}",
                self.path.display()
            ))
        };
        // The keys alone are read up front: a definition can be large, and a journal that holds
        // many revisions should not hold them all in memory at once.
        let keys: Vec<(String, i64)> = (|| {
            let mut statement =
                tx.prepare("SELECT workflow_id, revision FROM workflow_definitions")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()
        })()
        .map_err(|error| self.not_brought_forward(error))?;
        let mut rewritten = 0;
        for (workflow, revision) in keys {
            let stored: String = tx
                .query_row(
                    "SELECT definition_json FROM workflow_definitions
                     WHERE workflow_id = ?1 AND revision = ?2",
                    params![workflow, revision],
                    |row| row.get(0),
                )
                .map_err(|error| self.not_brought_forward(error))?;
            let emptied =
                without_variables(&stored).map_err(|why| unreadable(&workflow, revision, &why))?;
            if let Some(emptied) = emptied {
                tx.execute(
                    "UPDATE workflow_definitions SET definition_json = ?3
                     WHERE workflow_id = ?1 AND revision = ?2",
                    params![workflow, revision, emptied],
                )
                .map_err(|error| self.not_brought_forward(error))?;
                rewritten += 1;
            }
        }
        Ok(rewritten)
    }

    /// Whether SQLite refused because another connection has the file.
    fn is_in_use(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::SqliteFailure(failure, _)
                if matches!(
                    failure.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    }

    /// The refusal for a step that could not start or commit: another connection has the
    /// journal, or SQLite says what stopped it.
    fn not_brought_forward(&self, error: rusqlite::Error) -> AutomationError {
        if Self::is_in_use(&error) {
            return AutomationError::InvalidArgument(format!(
                "the workflow journal at {} could not be brought forward: another connection uses \
                 the journal. Stop whatever else has it open, then start the daemon again",
                self.path.display()
            ));
        }
        AutomationError::DatabaseError(error)
    }

    /// The refusal for a compaction that did not finish: what happened and what to do.
    fn not_compacted(&self, error: &rusqlite::Error) -> AutomationError {
        let cause = match error {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.code == rusqlite::ErrorCode::DiskFull =>
            {
                "there is no room for it. Free space in the directory that holds the journal and \
                 in the directory SQLite keeps temporary files in (on Unix, the first of \
                 SQLITE_TMPDIR, TMPDIR, /var/tmp, /usr/tmp, /tmp and the working directory that it \
                 can write to; on Windows, the directory that TMP, TEMP or USERPROFILE names, \
                 otherwise the Windows directory), each up to the size of the journal file"
                    .to_owned()
            }
            other if Self::is_in_use(other) => {
                "another connection uses the journal. Stop whatever else has it open".to_owned()
            }
            other => format!("SQLite said: {other}"),
        };
        AutomationError::InvalidArgument(format!(
            "the workflow journal at {} was rewritten without the environment variables its \
             definitions carried, but it could not be compacted to remove the old copies: \
             {cause}. Then start the daemon again",
            self.path.display()
        ))
    }

    /// Creates this journal's schema, or refuses a journal written to a different one.
    ///
    /// A journal carries the schema version it was written with. Reading one written to another
    /// version with statements meant for this one would fail later, somewhere unhelpful, so the
    /// refusal happens here and says what it found.
    fn init_schema(&self) -> Result<()> {
        self.bring_forward()?;
        let mut conn = self.lock();
        // The version is read, the decision is made and the schema is written under one write
        // lock, so two processes opening a new journal at the same time cannot have one of them
        // see the other's half-written state and refuse the journal it is about to share.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let found: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let empty: bool = tx.query_row(
            "SELECT COUNT(*) = 0 FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )?;

        // A journal at the version before the base holds the tables of the base: the statements
        // below find them made, and the version written at the end is the whole of its step.
        if !empty
            && found != SCHEMA_BEFORE_ONE_MORE_CODE
            && !(WORKFLOW_BASE_SCHEMA_VERSION..=WORKFLOW_SCHEMA_VERSION).contains(&found)
        {
            return Err(AutomationError::InvalidArgument(format!(
                "the workflow journal at {} was written to schema version {found}, and this build \
                 reads versions {WORKFLOW_BASE_SCHEMA_VERSION} to {WORKFLOW_SCHEMA_VERSION}",
                self.path.display()
            )));
        }

        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS workflow_definitions (
                workflow_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                definition_json TEXT NOT NULL,
                grant_reference TEXT NOT NULL,
                enabled INTEGER NOT NULL,
                paused INTEGER NOT NULL,
                installed_at_ms INTEGER NOT NULL,
                installed_under TEXT,
                PRIMARY KEY (workflow_id, revision)
            );

            CREATE TABLE IF NOT EXISTS causal_budgets (
                causal_root_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL DEFAULT 0,
                depth INTEGER NOT NULL,
                max_depth INTEGER NOT NULL,
                total_runs INTEGER NOT NULL,
                max_runs INTEGER NOT NULL,
                total_actions INTEGER NOT NULL,
                max_actions INTEGER NOT NULL,
                created_sessions INTEGER NOT NULL,
                max_sessions INTEGER NOT NULL,
                started_at_ms INTEGER NOT NULL,
                max_lifetime_ms INTEGER NOT NULL,
                paused INTEGER NOT NULL,
                exhausted INTEGER NOT NULL,
                attention_emitted INTEGER NOT NULL,
                rearmed_at_ms INTEGER,
                managed_spend INTEGER NOT NULL,
                max_managed_spend INTEGER NOT NULL,
                base_depth INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS workflow_runs (
                run_id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                trigger_event_id TEXT NOT NULL,
                causal_root_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                depth INTEGER NOT NULL,
                parent_run_id TEXT,
                parent_node_id TEXT,
                status TEXT NOT NULL,
                started_at_ms INTEGER NOT NULL,
                ended_at_ms INTEGER,
                deadline_ms INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS workflow_runs_by_root
                ON workflow_runs (causal_root_id);

            CREATE TABLE IF NOT EXISTS trigger_dedup (
                workflow_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                event_id TEXT NOT NULL,
                run_id TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (workflow_id, revision, event_id)
            );

            CREATE TABLE IF NOT EXISTS node_receipts (
                run_id TEXT NOT NULL,
                node_id TEXT NOT NULL,
                action_id TEXT NOT NULL,
                causal_parent TEXT,
                status TEXT NOT NULL,
                output_json TEXT,
                error_json TEXT,
                started_at_ms INTEGER NOT NULL,
                ended_at_ms INTEGER,
                PRIMARY KEY (run_id, node_id)
            );

            -- The journal's event stream. A row is never rewritten; its number is its position in
            -- the stream and the cursor its consumers record. A row is removed only once every
            -- consumer registered for its type has passed it.
            CREATE TABLE IF NOT EXISTS outbox_events (
                outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS outbox_events_by_type
                ON outbox_events (event_type, outbox_id);

            -- Each registered consumer and the position it has acted on.
            CREATE TABLE IF NOT EXISTS event_consumers (
                consumer TEXT PRIMARY KEY,
                position INTEGER NOT NULL,
                registered_at_ms INTEGER NOT NULL
            );

            -- The event types each consumer reads.
            CREATE TABLE IF NOT EXISTS event_subscriptions (
                consumer TEXT NOT NULL,
                event_type TEXT NOT NULL,
                PRIMARY KEY (consumer, event_type)
            );

            -- One row per admitted run, for the host-wide and per-grant rates, kept for as long
            -- as a rate counts it.
            CREATE TABLE IF NOT EXISTS run_admissions (
                admitted_at_ms INTEGER NOT NULL,
                grant_reference TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS run_admissions_by_time
                ON run_admissions (admitted_at_ms);

            -- One row per descendant a chain's exhausted budget refused: where an authorised rearm
            -- continues the chain from, each once, in the generation the rearm establishes.
            CREATE TABLE IF NOT EXISTS chain_continuations (
                causal_root_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                workflow_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                event_id TEXT NOT NULL,
                parent_run_id TEXT NOT NULL,
                parent_node_id TEXT NOT NULL,
                refused_at_ms INTEGER NOT NULL,
                PRIMARY KEY (workflow_id, revision, event_id)
            );

            -- One row per action, written in the transaction that performed it. Exactly one of
            -- the three outcome columns is set: there is no row for an action still under way.
            CREATE TABLE IF NOT EXISTS action_records (
                actor_id TEXT NOT NULL,
                action_id TEXT NOT NULL,
                method TEXT NOT NULL,
                payload_digest BLOB NOT NULL,
                result_json TEXT,
                run_id TEXT,
                error_code TEXT,
                error_detail TEXT,
                recorded_at_ms INTEGER NOT NULL,
                PRIMARY KEY (actor_id, action_id),
                CHECK ((result_json IS NOT NULL) + (run_id IS NOT NULL)
                       + (error_code IS NOT NULL) = 1)
            );
            ",
        )?;
        // Written only for a journal made here, and for one found at the version before the base,
        // whose step is the version alone. A journal found at the base or above keeps the version
        // it has: the hold on its stored apply nodes raises it, in the transaction that makes the
        // hold.
        if empty || found == SCHEMA_BEFORE_ONE_MORE_CODE {
            tx.pragma_update(None, "user_version", WORKFLOW_BASE_SCHEMA_VERSION)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Performs one action, or answers it from what an earlier submission of it recorded.
    ///
    /// Everything happens in one immediate transaction. The record is looked for first; when an
    /// earlier submission left one, it is returned and nothing is written. Otherwise `effect` runs
    /// with a [`Journal`] that asks the submission's admission before its first write, and what it
    /// returns is recorded beside everything it wrote:
    ///
    /// - `Ok((record, value))` commits the effect with `record`, and `value` comes back to the
    ///   caller as [`Acted::Performed`].
    /// - A refusal the host decided about the action itself commits whatever `effect` wrote in
    ///   deciding it (the pause a breached limit owes, the exhausted budget and its one attention
    ///   item) together with the refusal, so a repeat is refused the same way.
    /// - Anything else says nothing about the action: a journal that could not be written, a
    ///   grant store that could not be read, an admission that lapsed before the first write. The
    ///   transaction is abandoned with everything in it, and no record is left, so a later
    ///   submission is decided afresh.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::ActionIdentifierReused`] for an identifier spent on another
    /// action, and whatever `effect` returned.
    pub fn act<T>(
        &self,
        submitted: &Submitted<'_>,
        now_ms: u64,
        effect: impl FnOnce(&Journal<'_>) -> Result<(ActionRecord, T)>,
    ) -> Result<Acted<T>> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let journal = Journal {
            conn: &tx,
            admission: Some(submitted.admission),
            admitted: Cell::new(false),
            actor: Some(&submitted.key.actor_id),
        };
        if let Some(record) = journal.action_record(submitted.key)? {
            if let Some(answered) = submitted.answered {
                answered.store(true, std::sync::atomic::Ordering::Release);
            }
            return Ok(Acted::Answered(record));
        }
        match effect(&journal) {
            Ok((record, value)) => {
                // The record is a write like any other: an action whose effect wrote nothing is
                // still refused here when its admission has lapsed, and leaves no record.
                journal.admit()?;
                journal.record_action(submitted.key, &record, now_ms)?;
                tx.commit()?;
                Ok(Acted::Performed(value))
            }
            Err(error) if error.is_decided() => {
                // A refusal is recorded only under an admission that still stands. One decided
                // before the first write, a revision that is not installed among them, would
                // otherwise be retained for a submission whose admission lapsed while it waited.
                journal.admit()?;
                let refusal = ProtocolError::from(&error);
                journal.record_action(
                    submitted.key,
                    &ActionRecord::Refused {
                        code: refusal.code.as_str().to_owned(),
                        detail: refusal.message,
                    },
                    now_ms,
                )?;
                tx.commit()?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Reads what the journal recorded about one action, without performing anything.
    ///
    /// This is what answers a repeat before its freshness is considered: a retry after a lost
    /// reply carries the window it was first admitted under, and refusing it for that would deny a
    /// caller its own completed result.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationError::ActionIdentifierReused`] for an identifier spent on another
    /// action, and a storage error when the row cannot be read.
    pub fn recorded_action(&self, key: &ActionKey) -> Result<Option<ActionRecord>> {
        self.read(|journal| journal.action_record(key))
    }

    /// Installs a workflow definition revision as the host's owner would.
    ///
    /// # Errors
    ///
    /// As [`Journal::save_definition`].
    pub fn save_definition(
        &self,
        definition: &WorkflowDefinition,
        installed_at_ms: u64,
    ) -> Result<()> {
        // One transaction, so the revision, the hold on the others and the version that says the
        // hold was made are written together or not at all.
        self.write(|journal| journal.save_definition(definition, None, installed_at_ms))
    }

    /// Holds the apply nodes an earlier release stored, once, when this release first opens the
    /// journal.
    ///
    /// A journal below the hold's version whose revisions include one that carries an
    /// `apply_diff` node has each enabled, unpaused such revision paused, with a reason in words,
    /// and is raised to the hold's version, all in one transaction. A journal none of whose
    /// revisions carries one is not written, so a host that never stored the kind keeps the version
    /// it has. The owner's enable of a held revision is the act that lets its node
    /// apply. Called before the daemon recovers the runs a stopped daemon left, so no dispatch
    /// meets a node this has not judged.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or written.
    pub fn hold_stored_apply_nodes(&self, now_ms: u64) -> Result<()> {
        self.write(|journal| {
            if journal.version()? >= WORKFLOW_HOLD_SCHEMA_VERSION {
                return Ok(());
            }
            if journal.hold_apply_revisions(now_ms)? {
                journal.raise_for_hold()?;
            }
            Ok(())
        })
    }

    /// Loads an exact revision of a workflow definition with its operational state.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn get_definition(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
    ) -> Result<Option<InstalledDefinition>> {
        self.read(|journal| journal.definition(workflow_id, revision))
    }

    /// Sets the enabled state of an installed definition revision.
    ///
    /// # Errors
    ///
    /// As [`Journal::set_enabled`].
    pub fn set_enabled(&self, workflow_id: WorkflowId, revision: u64, enabled: bool) -> Result<()> {
        self.read(|journal| journal.set_enabled(workflow_id, revision, enabled))
    }

    /// Sets the paused state of an installed definition revision.
    ///
    /// # Errors
    ///
    /// As [`Journal::set_paused`].
    pub fn set_paused(&self, workflow_id: WorkflowId, revision: u64, paused: bool) -> Result<()> {
        self.read(|journal| journal.set_paused(workflow_id, revision, paused))
    }

    /// Reads the installed definitions, of one workflow or of all of them.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn list_definitions(
        &self,
        workflow_id: Option<WorkflowId>,
    ) -> Result<Vec<WorkflowDefinitionSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT workflow_id, revision, name, description, grant_reference, enabled,
                    installed_at_ms, paused
             FROM workflow_definitions
             WHERE ?1 IS NULL OR workflow_id = ?1
             ORDER BY workflow_id, revision ASC",
        )?;
        let rows = stmt.query_map(
            params![workflow_id.map(|id| id.to_string())],
            Self::parse_def_summary,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn parse_def_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowDefinitionSummary> {
        let wf_str: String = row.get(0)?;
        let rev: i64 = row.get(1)?;
        let name: String = row.get(2)?;
        let desc: Option<String> = row.get(3)?;
        let grant_str: String = row.get(4)?;
        let enabled: i64 = row.get(5)?;
        let installed: i64 = row.get(6)?;
        let paused: i64 = row.get(7)?;

        Ok(WorkflowDefinitionSummary {
            workflow_id: WorkflowId::new(parse_stored_uuid(&wf_str)?),
            revision: U64::new(rev as u64),
            name,
            description: Nullable::from(desc),
            grant_reference: GrantId::new(parse_stored_uuid(&grant_str)?),
            enabled: enabled != 0,
            paused: paused != 0,
            installed_at_ms: TimestampMs::new(installed as u64),
        })
    }

    /// Loads an existing causal budget if present.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn get_budget(&self, root_id: CausalRootId) -> Result<Option<CausalBudget>> {
        self.read(|journal| journal.load_budget(root_id))
    }

    /// Saves a causal budget.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn save_budget(&self, budget: &CausalBudget) -> Result<()> {
        self.read(|journal| journal.save_budget(budget))
    }

    /// Reserves one action of the causal budget, spending `managed_spend` of the chain's managed
    /// allowance, in one transaction with its refusal.
    ///
    /// This is the reservation of a chain that has no run behind it. The engine reserves what a
    /// node costs through [`Self::reserve_node_budget`], which pauses the node with its refusal.
    ///
    /// # Errors
    ///
    /// Returns the budget's `CAUSAL_LIMIT` refusal, or a stale generation.
    pub fn reserve_budget_action(
        &self,
        root_id: CausalRootId,
        generation: u64,
        managed_spend: u64,
        now_ms: u64,
    ) -> Result<()> {
        self.write(|journal| {
            decided(
                journal.reserve_in_budget(root_id, generation, now_ms, |budget| {
                    budget.reserve_action(managed_spend, now_ms)
                }),
            )
        })?
    }

    /// Reserves what dispatching a node costs its chain: the session the node creates, when it
    /// creates one, and its action. The reservation reads the generation from the run's own row,
    /// so a run that a rearm moved is met by the new budget.
    ///
    /// A refusal the host decided commits with the pause it owes: the exhausted budget, its
    /// attention record and the paused node and run are written in one transaction, so a rearm
    /// that finds the chain exhausted finds the run paused. Any other error abandons the
    /// transaction, and the caller pauses the node itself.
    ///
    /// # Errors
    ///
    /// Returns the budget's `CAUSAL_LIMIT` refusal, a stale generation, or a storage error.
    pub fn reserve_node_budget(
        &self,
        run_id: WorkflowRunId,
        node_id: &str,
        root_id: CausalRootId,
        creates_session: bool,
        managed_spend: u64,
        now_ms: u64,
    ) -> Result<()> {
        self.write(|journal| {
            let generation = journal.run_generation(run_id)?;
            let outcome = journal.reserve_in_budget(root_id, generation, now_ms, |budget| {
                if creates_session {
                    budget.reserve_session(now_ms)?;
                }
                budget.reserve_action(managed_spend, now_ms)
            });
            match decided(outcome)? {
                Ok(()) => Ok(Ok(())),
                Err(refusal) => {
                    journal.pause_refused_node(run_id, node_id, &refusal.to_string(), now_ms)?;
                    Ok(Err(refusal))
                }
            }
        })?
    }

    /// Clears a pause and records the recovery its attention item is waiting for, together.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn resume_workflow(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        now_ms: u64,
    ) -> Result<()> {
        self.write(|journal| journal.resume_workflow(workflow_id, revision, now_ms))
    }

    /// Pauses a workflow revision and records the attention item the pause owes, together.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn pause_workflow_on_breach(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        reason: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.write(|journal| {
            journal.pause_workflow_on_breach(workflow_id, revision, reason, now_ms)
        })
    }

    /// Runs `effect` inside one immediate transaction under the admission a caller was accepted
    /// under, committing only when it succeeds, and records nothing about the caller's action.
    ///
    /// The admission is asked inside the transaction, immediately before the first write, as it is
    /// for an action ([`Self::act`]). What this leaves out is the record of the action: for a
    /// request that carries its own natural key, a repeat is recognised by the state the effect
    /// reads and not by an answer kept for it.
    ///
    /// # Errors
    ///
    /// Returns whatever `effect` returns, and a storage error.
    pub fn guarded<T>(
        &self,
        admission: &(dyn Fn() -> Result<()> + Send + Sync),
        effect: impl FnOnce(&Journal<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let journal = Journal {
            conn: &tx,
            admission: Some(admission),
            admitted: Cell::new(false),
            actor: None,
        };
        let value = effect(&journal)?;
        tx.commit()?;
        Ok(value)
    }

    /// The generation a chain stands on when a rearm that left `leaves` has already put it there,
    /// and none when it has not, for a caller that may see the chain: a paired device
    /// (`caller_grant`) sees only a chain under the grant it holds.
    ///
    /// This is a read. It is what answers the repeat of a rearm that was performed, before the
    /// freshness a new rearm needs is asked of it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn rearmed_after(
        &self,
        root_id: CausalRootId,
        leaves: u64,
        caller_grant: Option<GrantId>,
    ) -> Result<Option<u64>> {
        self.read(|journal| {
            if let Some(held) = caller_grant
                && journal.chain_grant(root_id)? != Some(held)
            {
                return Ok(None);
            }
            journal.rearmed_after(root_id, leaves)
        })
    }

    /// Retrieves the durable run record the host verifies causal ancestry against.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn get_run_record(&self, run_id: WorkflowRunId) -> Result<Option<StoredRunRecord>> {
        self.read(|journal| journal.run_record(run_id))
    }

    /// Claims a node for dispatch, if the journal still has it waiting for one.
    ///
    /// The read of the status and the move to running are one statement, so a cancellation that
    /// lands between them cannot be lost: either it got there first and this returns false, or
    /// it finds the node already running and leaves it alone.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn claim_node_for_dispatch(&self, run_id: WorkflowRunId, node_id: &str) -> Result<bool> {
        let conn = self.lock();
        let claimed = conn.execute(
            "UPDATE node_receipts SET status = ?1
             WHERE run_id = ?2 AND node_id = ?3 AND status = ?4",
            params![
                NodeStatus::Running.as_str(),
                run_id.to_string(),
                node_id,
                NodeStatus::Pending.as_str(),
            ],
        )?;
        Ok(claimed > 0)
    }

    /// Records what a dispatched node came to, and the event that says so, if the node is still
    /// the dispatch's to settle.
    ///
    /// Only a node that is still running is settled. A node cancelled while its action ran keeps
    /// its cancellation: the host stopped asking, and an answer that arrived afterwards does not
    /// make the run one that completed. Returns whether the outcome was written.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn settle_node(&self, settlement: &NodeSettlement<'_>) -> Result<bool> {
        self.write(|journal| journal.settle_node(settlement))
    }

    /// Pauses a node that was never dispatched, for review, if it is still waiting.
    ///
    /// Returns whether the node was paused. A node the journal has already moved on, a cancelled
    /// one among them, is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn pause_waiting_node(
        &self,
        run_id: WorkflowRunId,
        node_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<bool> {
        let conn = self.lock();
        let paused = conn.execute(
            "UPDATE node_receipts SET status = ?1, error_json = ?2, ended_at_ms = ?3
             WHERE run_id = ?4 AND node_id = ?5 AND status = ?6",
            params![
                NodeStatus::Paused.as_str(),
                reason,
                stored(now_ms),
                run_id.to_string(),
                node_id,
                NodeStatus::Pending.as_str(),
            ],
        )?;
        Ok(paused > 0)
    }

    /// Pauses one node and its run because the host refused to dispatch it, in one transaction.
    ///
    /// Cancellation is terminal and a refusal never undoes it. A node that has already settled,
    /// a cancelled node among them, keeps the status it settled with, and a run that was
    /// cancelled stays cancelled: the host stopped asking, which is a different thing from the
    /// host refusing to go on.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn pause_on_refusal(
        &self,
        run_id: WorkflowRunId,
        node_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.write(|journal| journal.pause_refused_node(run_id, node_id, reason, now_ms))
    }

    /// Stops a run: every node still waiting or running is cancelled, and so is the run.
    ///
    /// A node that already settled keeps what it settled with, and a run that already finished is
    /// not reopened as a cancelled one. Nothing here says anything about an external side effect
    /// an already dispatched action may have had.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn cancel_run(&self, run_id: WorkflowRunId, reason: &str, now_ms: u64) -> Result<()> {
        self.write(|journal| journal.cancel_run(run_id, reason, now_ms))
    }

    /// Starts the oldest pending run of one workflow, when fewer than `running_limit` of its runs
    /// are running and its revision is enabled and unpaused, and answers it with the definition
    /// it runs and what `hold` made of it inside the transaction, before the run is running for
    /// anyone else to read.
    ///
    /// The count, the choice and the move to running are one transaction, so two callers cannot
    /// both take the last slot or both start the same run. The run's deadline starts here, because
    /// it measures the run's execution rather than its wait.
    ///
    /// `hold` takes the run's place before anything is written, and answers `None` when something
    /// else holds it: such a run is left pending and the claim answers `None` having written
    /// nothing, so it moves no change counter and wakes no one.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or written.
    pub fn claim_queued_run<H>(
        &self,
        workflow_id: WorkflowId,
        running_limit: u64,
        now_ms: u64,
        hold: impl FnOnce(WorkflowRunId) -> Option<H>,
    ) -> Result<Option<(StoredRunRecord, WorkflowDefinition, H)>> {
        self.write(|journal| {
            if journal.runs_in(workflow_id, WorkflowRunStatus::Running)? >= running_limit {
                return Ok(None);
            }
            let next = journal
                .conn
                .query_row(
                    &format!(
                        "SELECT {RUN_RECORD_COLUMNS} FROM workflow_runs r
                         WHERE r.workflow_id = ?1 AND r.status = ?2
                           AND EXISTS (
                               SELECT 1 FROM workflow_definitions d
                               WHERE d.workflow_id = r.workflow_id AND d.revision = r.revision
                                 AND d.enabled = 1 AND d.paused = 0
                           )
                         ORDER BY r.started_at_ms ASC, r.rowid ASC LIMIT 1"
                    ),
                    params![workflow_id.to_string(), WorkflowRunStatus::Pending.as_str()],
                    Journal::parse_run_record,
                )
                .optional()?;
            let Some(run) = next else {
                return Ok(None);
            };
            let Some(installed) = journal.definition(run.workflow_id, run.revision)? else {
                return Ok(None);
            };
            // Before the write, so that a run whose place another execution still holds is left
            // for the wake that its give-back makes.
            let Some(held) = hold(run.run_id) else {
                return Ok(None);
            };
            let deadline_ms =
                now_ms.saturating_add(installed.definition.deadlines.run_deadline_ms.get());
            journal.conn.execute(
                "UPDATE workflow_runs SET status = ?1, deadline_ms = ?2
                 WHERE run_id = ?3 AND status = ?4",
                params![
                    WorkflowRunStatus::Running.as_str(),
                    stored(deadline_ms),
                    run.run_id.to_string(),
                    WorkflowRunStatus::Pending.as_str(),
                ],
            )?;
            Ok(Some((run, installed.definition, held)))
        })
    }

    /// Lists the workflows that have a run waiting for a slot.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn workflows_with_queued_runs(&self) -> Result<Vec<WorkflowId>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT workflow_id FROM workflow_runs WHERE status = ?1
             ORDER BY workflow_id",
        )?;
        let rows = stmt.query_map(params![WorkflowRunStatus::Pending.as_str()], |row| {
            parse_stored_uuid(&row.get::<_, String>(0)?).map(WorkflowId::new)
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Reads the moment a running run's deadline passes, on the host's clock.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn run_deadline(&self, run_id: WorkflowRunId) -> Result<Option<u64>> {
        let conn = self.lock();
        let deadline: Option<i64> = conn
            .query_row(
                "SELECT deadline_ms FROM workflow_runs WHERE run_id = ?1",
                params![run_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(deadline.map(|deadline| u64::try_from(deadline).unwrap_or_default()))
    }

    /// Stops a run that exceeded one of its workflow's limits, in one transaction.
    ///
    /// The node whose action outlived the limit, when there is one, settles as the breach says:
    /// cancelled when its action was asked to stop, unknown when it could not be. Every node still
    /// waiting that depends, directly or through other waiting nodes, on an outcome that is not
    /// known pauses for review; every other node still waiting is cancelled; the run is cancelled;
    /// and the revision pauses with the attention item the pause owes. A crash therefore finds
    /// either none of this or all of it, and never a settled node whose run dispatches on. A node
    /// or a run that already settled keeps what it settled with. A run that was cancelled by
    /// request before the breach was found is left as it was: it exceeded no limit.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or written.
    pub fn stop_run_on_breach(&self, breach: &Breach<'_>) -> Result<()> {
        self.write(|journal| {
            let Some(run) = journal.run_record(breach.run_id)? else {
                return Ok(());
            };
            // A run cancelled by request before this transaction exceeded no limit, whatever its
            // clock said when the breach was found: nothing is paused and no notice is raised.
            let cancelled: i64 = journal.conn.query_row(
                "SELECT COUNT(*) FROM workflow_runs WHERE run_id = ?1 AND status = ?2",
                params![
                    breach.run_id.to_string(),
                    WorkflowRunStatus::Cancelled.as_str()
                ],
                |row| row.get(0),
            )?;
            if cancelled > 0 {
                return Ok(());
            }
            if let Some(outlived) = &breach.outlived {
                journal.settle_node(&NodeSettlement {
                    run_id: breach.run_id,
                    node_id: outlived.node_id,
                    status: outlived.status,
                    output: None,
                    error: Some(outlived.detail),
                    produced: None,
                    at_ms: breach.at_ms,
                })?;
            }
            if let Some(installed) = journal.definition(run.workflow_id, run.revision)? {
                let statuses = journal.node_statuses(breach.run_id)?;
                let review = format!(
                    "{}: the run stopped, and this node waits for review because a node it \
                     depends on has an outcome that is not known",
                    breach.reason
                );
                for node_id in awaiting_review(&installed.definition, &statuses) {
                    journal.conn.execute(
                        "UPDATE node_receipts SET status = ?1, error_json = ?2, ended_at_ms = ?3
                         WHERE run_id = ?4 AND node_id = ?5 AND status = ?6",
                        params![
                            NodeStatus::Paused.as_str(),
                            review,
                            stored(breach.at_ms),
                            breach.run_id.to_string(),
                            node_id,
                            NodeStatus::Pending.as_str(),
                        ],
                    )?;
                }
            }
            journal.cancel_run(breach.run_id, breach.reason, breach.at_ms)?;
            journal.pause_workflow_on_breach(
                run.workflow_id,
                run.revision,
                breach.reason,
                breach.at_ms,
            )
        })
    }

    /// Records where a run ended, unless it was cancelled, which is terminal.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be written.
    pub fn finish_run(
        &self,
        run_id: WorkflowRunId,
        status: WorkflowRunStatus,
        ended_at_ms: u64,
    ) -> Result<()> {
        self.write(|journal| {
            let finished = journal.conn.execute(
                "UPDATE workflow_runs SET status = ?1, ended_at_ms = ?2
                 WHERE run_id = ?3 AND status <> ?4",
                params![
                    status.as_str(),
                    stored(ended_at_ms),
                    run_id.to_string(),
                    WorkflowRunStatus::Cancelled.as_str(),
                ],
            )?;
            if finished > 0 {
                journal.record_run_settled(run_id, status, ended_at_ms)?;
            }
            Ok(())
        })
    }

    /// Reports whether a workflow revision is currently paused.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn is_paused(&self, workflow_id: WorkflowId, revision: u64) -> Result<bool> {
        self.read(|journal| journal.is_paused(workflow_id, revision))
    }

    /// Reports whether this trigger has already been recorded for this revision.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn trigger_is_recorded(
        &self,
        workflow_id: WorkflowId,
        revision: u64,
        event_id: &str,
    ) -> Result<bool> {
        self.read(|journal| journal.trigger_is_recorded(workflow_id, revision, event_id))
    }

    /// Reads one run's recorded status.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn run_status(&self, run_id: WorkflowRunId) -> Result<Option<WorkflowRunStatus>> {
        let conn = self.lock();
        let status: Option<String> = conn
            .query_row(
                "SELECT status FROM workflow_runs WHERE run_id = ?1",
                params![run_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(status.and_then(|value| WorkflowRunStatus::from_wire(&value)))
    }

    /// Reads one node's recorded status.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn node_status(&self, run_id: WorkflowRunId, node_id: &str) -> Result<Option<NodeStatus>> {
        let conn = self.lock();
        let status: Option<String> = conn
            .query_row(
                "SELECT status FROM node_receipts WHERE run_id = ?1 AND node_id = ?2",
                params![run_id.to_string(), node_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(status.and_then(|value| NodeStatus::from_wire(&value)))
    }

    /// Reads the grant a run acts under.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn run_grant(&self, run_id: WorkflowRunId) -> Result<Option<GrantId>> {
        self.read(|journal| journal.run_grant(run_id))
    }

    /// Reads the grant a causal chain belongs to.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn chain_grant(&self, root_id: CausalRootId) -> Result<Option<GrantId>> {
        self.read(|journal| journal.chain_grant(root_id))
    }

    /// Commits a trigger, run, and budget reservation together in one local transaction, for a
    /// caller outside the service: the run starts at once, and a new root inherits section 25's
    /// defaults and no managed allowance.
    ///
    /// # Errors
    ///
    /// As [`Journal::commit_trigger_and_run`].
    pub fn commit_trigger_and_run(
        &self,
        run_id: WorkflowRunId,
        definition: &WorkflowDefinition,
        event_id: &str,
        causal_ctx: &CausalContext,
        now_ms: u64,
    ) -> Result<CausalBudget> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let outcome = Journal::unguarded(&tx).commit_trigger_and_run(
            run_id,
            definition,
            event_id,
            causal_ctx,
            now_ms,
            Placement::Start,
            Inherited::DEFAULTS,
        );
        // A budget refusal writes the exhaustion it owes; every other refusal wrote nothing.
        if outcome.is_ok() || matches!(outcome, Err(AutomationError::CausalLimitExhausted { .. })) {
            tx.commit()?;
        }
        outcome
    }

    /// Reads run summaries.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn list_runs(&self, workflow_id: Option<WorkflowId>) -> Result<Vec<WorkflowRunSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {RUN_SUMMARY_COLUMNS} FROM workflow_runs
             WHERE ?1 IS NULL OR workflow_id = ?1
             ORDER BY started_at_ms DESC"
        ))?;
        let rows = stmt.query_map(
            params![workflow_id.map(|id| id.to_string())],
            Journal::parse_run_summary,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Reads one run's summary, as it stands now.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn run_summary(&self, run_id: WorkflowRunId) -> Result<Option<WorkflowRunSummary>> {
        self.read(|journal| journal.run_summary(run_id))
    }

    /// Reads node receipts for a run.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn list_node_receipts(&self, run_id: WorkflowRunId) -> Result<Vec<NodeReceiptSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT node_id, action_id, causal_parent, status, output_json, started_at_ms,
                    ended_at_ms
             FROM node_receipts WHERE run_id = ?1",
        )?;
        let rows = stmt.query_map(params![run_id.to_string()], |row| {
            let node_id: String = row.get(0)?;
            let action_str: String = row.get(1)?;
            let causal_parent: Option<String> = row.get(2)?;
            let status_str: String = row.get(3)?;
            let output: Option<String> = row.get(4)?;
            let started: i64 = row.get(5)?;
            let ended: Option<i64> = row.get(6)?;
            // The journal wrote this output from a typed one, so one it cannot read back is a
            // corrupt row, reported as one rather than shown as something else.
            let output = output
                .map(|value| {
                    serde_json::from_str::<NodeOutput>(&value).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            4,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })
                })
                .transpose()?;

            Ok(NodeReceiptSummary {
                run_id,
                node_id,
                action_id: ActionId::new(parse_stored_uuid(&action_str)?),
                causal_parent: Nullable::from(causal_parent),
                status: NodeStatus::from_wire(&status_str).unwrap_or(NodeStatus::Pending),
                output: Nullable::from(output),
                started_at_ms: TimestampMs::new(started as u64),
                ended_at_ms: Nullable::from(ended.map(|v| TimestampMs::new(v as u64))),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Lets one consumer act on the next event after its position, in one transaction with its
    /// own position moving past it.
    ///
    /// This is the consumer rule of the journal's stream for a consumer whose effects are in this
    /// journal: what it does about an event and the fact that it has done it commit together, so
    /// a host that stops at any point neither skips the event nor acts on it twice. Returns what
    /// `act` returned, or nothing when there is no event after the position. When `act` fails,
    /// nothing it wrote is kept and the position does not move.
    ///
    /// # Errors
    ///
    /// Returns a storage error, a refusal for a consumer that never registered, or what `act`
    /// returned.
    pub fn consume<T>(
        &self,
        consumer: &str,
        event_types: &[&str],
        act: impl FnOnce(&Journal<'_>, &JournalEvent) -> Result<T>,
    ) -> Result<Option<T>> {
        self.write(|journal| {
            let position = journal.consumer_position(consumer)?.ok_or_else(|| {
                AutomationError::InvalidArgument(format!(
                    "{consumer} is not a registered consumer of this journal's events"
                ))
            })?;
            let Some(event) = journal
                .events_after(position, event_types, 1)?
                .into_iter()
                .next()
            else {
                return Ok(None);
            };
            let value = act(journal, &event)?;
            journal.advance_consumer(consumer, event.sequence)?;
            Ok(Some(value))
        })
    }

    /// Lists the runs the journal holds as running: the ones a stopped host may have been
    /// dispatching. A run still waiting for a slot is not among them; it waits on.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn running_runs(&self) -> Result<Vec<StoredRunRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {RUN_RECORD_COLUMNS} FROM workflow_runs WHERE status = ?1
             ORDER BY started_at_ms ASC"
        ))?;
        let rows = stmt.query_map(
            params![WorkflowRunStatus::Running.as_str()],
            Journal::parse_run_record,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Takes up a run whose execution ended without settling it, if the journal still holds it as
    /// running, and settles every node of it that was running as unknown.
    ///
    /// The node was claimed for dispatch, so its action may have been performed, and nothing this
    /// host holds says whether it was. Each settlement commits its event, as any other does.
    /// Returns whether the run is still running, which is whether there is anything to take up: a
    /// run whose execution settled it after the caller last read it is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read or written.
    pub fn settle_interrupted_run(
        &self,
        run_id: WorkflowRunId,
        reason: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.write(|journal| {
            let status: Option<String> = journal
                .conn
                .query_row(
                    "SELECT status FROM workflow_runs WHERE run_id = ?1",
                    params![run_id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if status.as_deref() != Some(WorkflowRunStatus::Running.as_str()) {
                return Ok(false);
            }
            let mut stmt = journal
                .conn
                .prepare("SELECT node_id FROM node_receipts WHERE run_id = ?1 AND status = ?2")?;
            let interrupted = stmt
                .query_map(
                    params![run_id.to_string(), NodeStatus::Running.as_str()],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for node_id in &interrupted {
                journal.settle_node(&NodeSettlement {
                    run_id,
                    node_id,
                    status: NodeStatus::Unknown,
                    output: None,
                    error: Some(reason),
                    produced: None,
                    at_ms: now_ms,
                })?;
            }
            Ok(true)
        })
    }

    /// Reads the attention records the attention consumer has not acknowledged yet.
    ///
    /// The records outlive a restart, and nothing removes one before the attention consumer has
    /// passed it, so a host that stopped between a pause and its delivery still raises the item
    /// when it comes back.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read, and a refusal naming the row when one
    /// cannot be understood.
    pub fn pending_attention(&self) -> Result<Vec<AttentionOutboxRecord>> {
        self.read(|journal| {
            let position = journal
                .consumer_position(ATTENTION_CONSUMER)?
                .unwrap_or_default();
            Ok(journal
                .events_after(position, ATTENTION_EVENTS, usize::MAX)?
                .iter()
                .filter_map(AttentionOutboxRecord::of)
                .collect())
        })
    }

    /// Returns where a consumer has read to, or `None` for one that never registered.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn consumer_position(&self, consumer: &str) -> Result<Option<u64>> {
        self.read(|journal| journal.consumer_position(consumer))
    }

    /// Registers a consumer of the event types it reads, if it is not registered already.
    ///
    /// # Errors
    ///
    /// As [`Journal::register_consumer`].
    pub fn register_consumer(
        &self,
        consumer: &str,
        event_types: &[&str],
        now_ms: u64,
    ) -> Result<u64> {
        self.write(|journal| journal.register_consumer(consumer, event_types, now_ms))
    }

    /// Reads the events after `position` whose type is one of `event_types`, oldest first.
    ///
    /// # Errors
    ///
    /// As [`Journal::events_after`].
    pub fn events_after(
        &self,
        position: u64,
        event_types: &[&str],
        limit: usize,
    ) -> Result<Vec<JournalEvent>> {
        self.read(|journal| journal.events_after(position, event_types, limit))
    }

    /// Records that a consumer has acted on every event up to `position`.
    ///
    /// # Errors
    ///
    /// As [`Journal::advance_consumer`].
    pub fn acknowledge(&self, consumer: &str, position: u64) -> Result<()> {
        self.write(|journal| journal.advance_consumer(consumer, position))
    }

    /// Removes the events every consumer that reads them has passed.
    ///
    /// The rule is the consumer contract's: an event is removed only once every consumer
    /// registered for its type has acknowledged a position at or past it, and an event of a type
    /// no consumer is registered for is never removed. So an attention record waits in the stream
    /// for the attention state that has not registered yet, however far the trigger dispatcher
    /// has read. Returns how many events were removed.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn prune(&self) -> Result<usize> {
        self.write(|journal| {
            Ok(journal.conn.execute(
                "DELETE FROM outbox_events
                 WHERE EXISTS (
                     SELECT 1 FROM event_subscriptions s
                     WHERE s.event_type = outbox_events.event_type
                 )
                 AND outbox_id <= (
                     SELECT MIN(c.position) FROM event_consumers c
                     JOIN event_subscriptions s ON s.consumer = c.consumer
                     WHERE s.event_type = outbox_events.event_type
                 )",
                [],
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::create_workflow_definition;
    use kr_protocol::scalars::Uuid;

    fn test_wf_id(v: u8) -> WorkflowId {
        WorkflowId::new(Uuid::from_bytes([v; 16]))
    }

    fn test_grant_id(v: u8) -> GrantId {
        GrantId::new(Uuid::from_bytes([v; 16]))
    }

    fn key(action: &str, method: &str) -> ActionKey {
        ActionKey {
            actor_id: "tester".to_owned(),
            action_id: action.to_owned(),
            method: method.to_owned(),
            digest: vec![1, 2, 3],
        }
    }

    #[test]
    fn store_persists_definitions_and_survives() {
        let store = WorkflowStore::in_memory().unwrap();
        let wf_id = test_wf_id(1);
        let grant_id = test_grant_id(1);

        let def = create_workflow_definition(wf_id, 1, "test-wf", grant_id, vec![], vec![]);
        store.save_definition(&def, 1000).unwrap();

        let loaded = store.get_definition(wf_id, 1).unwrap().unwrap();
        assert_eq!(loaded.definition.name, "test-wf");
        assert_eq!(loaded.definition.revision.get(), 1);
    }

    #[test]
    fn trigger_deduplication_prevents_duplicate_runs() {
        let store = WorkflowStore::in_memory().unwrap();
        let wf_id = test_wf_id(1);
        let grant_id = test_grant_id(1);
        let def = create_workflow_definition(wf_id, 1, "dedup-wf", grant_id, vec![], vec![]);
        store.save_definition(&def, 1000).unwrap();

        let causal = CausalContext::new_root();
        let run1 = WorkflowRunId::new(Uuid::from_bytes([10; 16]));

        store
            .commit_trigger_and_run(run1, &def, "evt-123", &causal, 1000)
            .unwrap();

        let run2 = WorkflowRunId::new(Uuid::from_bytes([11; 16]));
        let err = store
            .commit_trigger_and_run(run2, &def, "evt-123", &causal, 1000)
            .unwrap_err();
        assert!(matches!(err, AutomationError::DuplicateTrigger { .. }));
    }

    /// Whoever waits on the journal is told about every commit that changed a row,
    /// whichever way it was made. An action's own transaction, a refusal it recorded and a
    /// registration are all seen; a read, a repeat answered from a record and a registration that
    /// was already made, which wrote nothing, are not.
    #[test]
    fn the_journal_announces_each_commit_that_changed_a_row_and_no_other_statement() {
        let store = WorkflowStore::in_memory().unwrap();
        let mut changes = store.changes();
        let announced = |changes: &mut tokio::sync::watch::Receiver<u64>| {
            let moved = changes.has_changed().unwrap();
            changes.borrow_and_update();
            moved
        };
        assert!(
            !announced(&mut changes),
            "nothing has happened since the receiver was made"
        );

        assert_eq!(store.register_consumer("reader", &["t"], 1_000).unwrap(), 0);
        assert!(announced(&mut changes), "a registration that wrote");
        store.register_consumer("reader", &["t"], 1_001).unwrap();
        store.consumer_position("reader").unwrap();
        store.events_after(0, &["t"], 10).unwrap();
        store.get_definition(test_wf_id(2), 1).unwrap();
        assert!(
            !announced(&mut changes),
            "a registration made before, and reads, wrote nothing"
        );

        let def =
            create_workflow_definition(test_wf_id(2), 1, "seen", test_grant_id(2), vec![], vec![]);
        let admit = || Ok(());
        let installing = key("seen-1", "workflow.install");
        let submit = |key| Submitted {
            answered: None,
            key,
            admission: &admit,
            caller_grant: None,
        };
        store
            .act(&submit(&installing), 1_000, |journal| {
                journal.save_definition(&def, None, 1_000)?;
                Ok((ActionRecord::done(&"installed")?, ()))
            })
            .unwrap();
        assert!(announced(&mut changes), "an action that was performed");
        let repeated = store
            .act(
                &submit(&installing),
                1_001,
                |_| -> Result<(ActionRecord, ())> {
                    panic!("a recorded action is not performed a second time")
                },
            )
            .unwrap();
        assert!(matches!(repeated, Acted::Answered(_)));
        assert!(
            !announced(&mut changes),
            "a repeat answered from its record"
        );

        let refusing = key("seen-2", "workflow.run");
        let refused = store.act(
            &submit(&refusing),
            1_002,
            |journal| -> Result<(ActionRecord, ())> {
                journal.record_event(
                    &JournalEventKind::WorkflowResumed {
                        workflow_id: test_wf_id(2),
                        revision: 1,
                    },
                    1_002,
                )?;
                Err(AutomationError::InvalidArgument("refused".to_owned()))
            },
        );
        assert!(refused.is_err());
        assert!(
            announced(&mut changes),
            "a refusal the host decided is recorded with what it wrote, and is seen"
        );
    }

    /// An effect and its record are one transaction: an action that was performed always has
    /// its record, and a submission whose admission lapsed leaves neither.
    #[test]
    fn an_action_and_its_record_commit_together_or_not_at_all() {
        let store = WorkflowStore::in_memory().unwrap();
        let def = create_workflow_definition(
            test_wf_id(2),
            1,
            "recorded",
            test_grant_id(2),
            vec![],
            vec![],
        );

        let refuse = || -> Result<()> {
            Err(AutomationError::Lapsed {
                code: kr_protocol::error::ErrorCode::PermissionDenied,
                detail: "the admission was withdrawn".to_owned(),
            })
        };
        let installing = key("a-1", "workflow.install");
        let error = store
            .act(
                &Submitted {
                    answered: None,
                    key: &installing,
                    admission: &refuse,
                    caller_grant: None,
                },
                1_000,
                |journal| {
                    journal.save_definition(&def, None, 1_000)?;
                    Ok((ActionRecord::done(&"installed")?, ()))
                },
            )
            .expect_err("a lapsed admission writes nothing");
        assert!(matches!(error, AutomationError::Lapsed { .. }), "{error}");
        assert!(store.get_definition(test_wf_id(2), 1).unwrap().is_none());
        assert!(store.recorded_action(&installing).unwrap().is_none());

        let admit = || Ok(());
        let acted = store
            .act(
                &Submitted {
                    answered: None,
                    key: &installing,
                    admission: &admit,
                    caller_grant: None,
                },
                1_000,
                |journal| {
                    journal.save_definition(&def, None, 1_000)?;
                    Ok((ActionRecord::done(&"installed")?, ()))
                },
            )
            .unwrap();
        assert!(matches!(acted, Acted::Performed(())));
        assert!(store.get_definition(test_wf_id(2), 1).unwrap().is_some());

        // The repeat is answered from the record, and its effect is never run.
        let repeated = store
            .act(
                &Submitted {
                    answered: None,
                    key: &installing,
                    admission: &admit,
                    caller_grant: None,
                },
                1_001,
                |_| -> Result<(ActionRecord, ())> {
                    panic!("a recorded action is not performed a second time")
                },
            )
            .unwrap();
        assert!(matches!(
            repeated,
            Acted::Answered(ActionRecord::Done { .. })
        ));

        // The same identifier carrying something else is another action.
        let mut reused = installing.clone();
        reused.digest = vec![9];
        let error = store
            .act(
                &Submitted {
                    answered: None,
                    key: &reused,
                    admission: &admit,
                    caller_grant: None,
                },
                1_002,
                |_| -> Result<(ActionRecord, ())> {
                    panic!("a reused identifier performs nothing")
                },
            )
            .expect_err("a reused identifier is refused");
        assert!(
            matches!(error, AutomationError::ActionIdentifierReused { .. }),
            "{error}"
        );
    }

    /// A refusal the host decided is recorded with whatever it wrote in deciding it, so a repeat is
    /// refused the same way and the effect of the refusal is not lost.
    #[test]
    fn a_decided_refusal_is_recorded_with_its_own_effect() {
        let store = WorkflowStore::in_memory().unwrap();
        let def = create_workflow_definition(
            test_wf_id(3),
            1,
            "refused",
            test_grant_id(3),
            vec![],
            vec![],
        );
        store.save_definition(&def, 1_000).unwrap();

        let admit = || Ok(());
        let breaching = key("a-2", "workflow.run");
        let error = store
            .act(
                &Submitted {
                    answered: None,
                    key: &breaching,
                    admission: &admit,
                    caller_grant: None,
                },
                1_000,
                |journal| -> Result<(ActionRecord, ())> {
                    journal.pause_workflow_on_breach(test_wf_id(3), 1, "too many", 1_000)?;
                    Err(AutomationError::RateLimitExceeded {
                        reason: "too many".to_owned(),
                    })
                },
            )
            .expect_err("the breach is refused");
        assert!(matches!(error, AutomationError::RateLimitExceeded { .. }));
        assert!(
            store.is_paused(test_wf_id(3), 1).unwrap(),
            "the pause was kept"
        );
        assert!(matches!(
            store.recorded_action(&breaching).unwrap(),
            Some(ActionRecord::Refused { code, .. }) if code == "RATE_LIMITED"
        ));
    }

    // ----------------------------------------------------------------------------------------
    // Bringing a version 6 journal forward.
    // ----------------------------------------------------------------------------------------

    const PLANTED: &str = "planted-secret-value-9c1e";

    /// A create node's parameters as an earlier build stored them, holding `PLANTED`.
    fn create_node(
        node_id: &str,
        variables: &[(&str, &str)],
    ) -> kr_protocol::automation::WorkflowNode {
        let mut params: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&serde_json::json!({
                "environment_id": "05050505-0505-0505-0505-050505050505",
                "presentation": "invisible",
                "shell": null,
                "shell_mode": "native_compat",
                "cwd": null,
                "dimensions": null,
                "worker_profile": "headless_user",
                "environment_snapshot": [],
                "palette": null,
                "launch_profile": { "command_integrations": [] },
                "terminal": null,
            }))
            .expect("text"),
        )
        .expect("parameters");
        params["environment_snapshot"] = variables
            .iter()
            .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
            .collect();
        kr_protocol::automation::WorkflowNode {
            node_id: node_id.to_owned(),
            action_kind: WorkflowActionKind::CreateSession,
            action_params: params.to_string(),
            declared_environment: Nullable::null(),
        }
    }

    /// Stores `definition` as a build that did not refuse variables did.
    fn plant(connection: &Connection, definition: &WorkflowDefinition) {
        connection
            .execute(
                "INSERT INTO workflow_definitions (
                    workflow_id, revision, name, description, definition_json,
                    grant_reference, enabled, paused, installed_at_ms, installed_under
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, 1000, NULL)",
                params![
                    definition.workflow_id.to_string(),
                    i64::try_from(definition.revision.get()).expect("a revision"),
                    definition.name,
                    definition.description.as_ref(),
                    serde_json::to_string(definition).expect("text"),
                    definition.grant_reference.to_string(),
                ],
            )
            .expect("a row an earlier build wrote");
    }

    /// A definition whose create node carries `PLANTED`, with a description long enough that the
    /// nodes, which follow it, are in pages of their own: a row that fits one page is rewritten in
    /// place, and a row of several leaves pages free that still hold what it held.
    fn a_definition_that_carries_a_variable(workflow: u8) -> WorkflowDefinition {
        let mut definition = create_workflow_definition(
            test_wf_id(workflow),
            1,
            "an-earlier-build",
            test_grant_id(workflow),
            vec![create_node("one", &[("KR_PLANTED", PLANTED)])],
            vec![],
        );
        definition.description = Nullable::some("d".repeat(24_000));
        definition
    }

    /// Makes a journal in `directory` as a build at version 6 left it: one revision with a create
    /// node that carries `PLANTED`, in the given journal mode. The connection that is returned is
    /// the one that wrote it, kept open: a log is taken in when its last connection closes, so
    /// with this one held the log still has what was written when the next open starts.
    fn a_journal_at_version_6(directory: &Path, mode: &str) -> Connection {
        drop(WorkflowStore::open(directory).expect("a journal"));
        let keeper = Connection::open(directory.join(WORKFLOW_DB_NAME)).expect("opens");
        let _: String = keeper
            .query_row(&format!("PRAGMA journal_mode = {mode}"), [], |row| {
                row.get(0)
            })
            .expect("mode");
        plant(&keeper, &a_definition_that_carries_a_variable(1));
        keeper
            .pragma_update(None, "user_version", SCHEMA_WITH_VARIABLES)
            .expect("version");
        keeper
    }

    fn on_disk(directory: &Path) -> Vec<u8> {
        let mut bytes = Vec::new();
        for name in ["workflows.db", "workflows.db-wal", "workflows.db-journal"] {
            if let Ok(read) = std::fs::read(directory.join(name)) {
                bytes.extend(read);
            }
        }
        bytes
    }

    fn holds(bytes: &[u8], needle: &str) -> bool {
        bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    fn version_of(directory: &Path) -> u32 {
        Connection::open(directory.join(WORKFLOW_DB_NAME))
            .expect("opens")
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("version")
    }

    /// A step that stops before the version moves leaves the journal at 6, and the next open does
    /// it again from the start: the old copies are gone only when it has finished.
    #[test]
    fn a_compaction_that_fails_stops_the_open_and_the_next_open_finishes_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let keeper = a_journal_at_version_6(directory.path(), "delete");
        {
            let path = directory.path().join(WORKFLOW_DB_NAME);
            let store = WorkflowStore::around(Connection::open(&path).expect("opens"), path);
            let error = store
                .bring_forward_compacting(|_| Err(rusqlite::Error::InvalidQuery))
                .expect_err("a compaction that fails stops the open");
            let said = error.to_string();
            assert!(
                said.contains("could not be compacted") && said.contains("start the daemon again"),
                "{said}"
            );
            assert!(!said.contains(PLANTED), "{said}");
        }
        assert_eq!(version_of(directory.path()), SCHEMA_WITH_VARIABLES);
        assert!(
            holds(&on_disk(directory.path()), PLANTED),
            "the old copy is still in a free page: the open that failed did not finish"
        );

        drop(keeper);
        let finished = WorkflowStore::open(directory.path()).expect("the next open finishes it");
        assert!(!holds(&on_disk(directory.path()), PLANTED));
        drop(finished);
        assert_eq!(version_of(directory.path()), WORKFLOW_BASE_SCHEMA_VERSION);
    }

    /// A log another connection keeps from being taken in still holds the old copies, so the open
    /// is refused until nothing else has the journal open.
    #[test]
    fn a_log_a_reader_keeps_from_being_taken_in_stops_the_open() {
        let directory = tempfile::tempdir().expect("a directory");
        let keeper = a_journal_at_version_6(directory.path(), "wal");
        drop(keeper);
        let reader = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        reader.execute_batch("BEGIN").expect("begins");
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM workflow_definitions", [], |row| {
                row.get(0)
            })
            .expect("reads, and holds the log");

        let error = WorkflowStore::open(directory.path())
            .expect_err("a log a reader holds is not taken in");
        let said = error.to_string();
        assert!(
            said.contains("write-ahead log still holds the old copies"),
            "{said}"
        );
        assert!(!said.contains(PLANTED), "{said}");
        assert_eq!(version_of(directory.path()), SCHEMA_WITH_VARIABLES);

        reader.execute_batch("COMMIT").expect("ends");
        drop(reader);
        let store = WorkflowStore::open(directory.path()).expect("the next open finishes it");
        assert!(!holds(&on_disk(directory.path()), PLANTED));
        drop(store);
        assert_eq!(version_of(directory.path()), WORKFLOW_BASE_SCHEMA_VERSION);
    }

    /// A stored definition that cannot be read cannot be shown to hold no variables: the open
    /// stops, names which one and says nothing of what it holds, and the rows it did read are as
    /// they were.
    #[test]
    fn a_definition_that_cannot_be_read_stops_the_open_and_changes_nothing() {
        for (case, text) in [
            ("not a document", "this is not json".to_owned()),
            ("no nodes", serde_json::json!({ "name": "x" }).to_string()),
            (
                "parameters that are not text",
                serde_json::json!({
                    "nodes": [{ "node_id": "a", "action_kind": "create_session", "action_params": 7 }]
                })
                .to_string(),
            ),
            (
                "parameters that are not an object",
                serde_json::json!({
                    "nodes": [{ "node_id": "a", "action_kind": "create_session", "action_params": "[]" }]
                })
                .to_string(),
            ),
            (
                "parameters that are not a document",
                serde_json::json!({
                    "nodes": [{
                        "node_id": "a",
                        "action_kind": "create_session",
                        "action_params": format!("{PLANTED} is not json"),
                    }]
                })
                .to_string(),
            ),
        ] {
            let directory = tempfile::tempdir().expect("a directory");
            drop(a_journal_at_version_6(directory.path(), "delete"));
            let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
            connection
                .execute(
                    "INSERT INTO workflow_definitions (
                        workflow_id, revision, name, description, definition_json,
                        grant_reference, enabled, paused, installed_at_ms, installed_under
                    ) VALUES (?1, 1, 'broken', NULL, ?2, ?3, 0, 0, 1000, NULL)",
                    params![test_wf_id(9).to_string(), text, test_grant_id(9).to_string()],
                )
                .expect("a row an earlier build could not have written");
            drop(connection);
            let before = on_disk(directory.path());

            let error = WorkflowStore::open(directory.path())
                .expect_err(&format!("{case}: the open stops"));
            let said = error.to_string();
            assert!(
                said.contains(&test_wf_id(9).to_string()) && said.contains("revision 1"),
                "{case}: {said}"
            );
            assert!(!said.contains(PLANTED), "{case}: {said}");
            assert_eq!(version_of(directory.path()), SCHEMA_WITH_VARIABLES, "{case}");
            assert_eq!(on_disk(directory.path()), before, "{case}: nothing was written");
        }
    }

    /// A journal that holds no variables is brought forward by its version alone: no definition is
    /// rewritten, and what the journal keeps of runs and actions is not touched.
    #[test]
    fn a_journal_with_no_variables_comes_forward_with_its_rows_as_they_were() {
        let directory = tempfile::tempdir().expect("a directory");
        {
            let store = WorkflowStore::open(directory.path()).expect("a journal");
            let definition = create_workflow_definition(
                test_wf_id(1),
                1,
                "clean",
                test_grant_id(1),
                vec![create_node("one", &[])],
                vec![],
            );
            store.save_definition(&definition, 1000).expect("saves");
        }
        let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        connection
            .execute(
                "INSERT INTO action_records (
                    actor_id, action_id, method, payload_digest, result_json, recorded_at_ms
                ) VALUES ('a', 'b', 'workflow.install', x'0102', '{\"revision\":\"1\"}', 5)",
                [],
            )
            .expect("an action's record");
        connection
            .pragma_update(None, "user_version", SCHEMA_WITH_VARIABLES)
            .expect("version");
        let dump = |connection: &Connection| -> Vec<String> {
            [
                "workflow_definitions",
                "action_records",
                "workflow_runs",
                "node_receipts",
            ]
            .iter()
            .flat_map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM {table}"))
                    .expect("prepares");
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| {
                        Ok((0..columns)
                            .map(|at| format!("{:?}", row.get_ref(at).expect("a column")))
                            .collect::<Vec<_>>()
                            .join("|"))
                    })
                    .expect("queries")
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .expect("rows");
                rows.into_iter().map(move |row| format!("{table}: {row}"))
            })
            .collect()
        };
        let before = dump(&connection);
        drop(connection);
        assert!(!before.is_empty());

        drop(WorkflowStore::open(directory.path()).expect("comes forward"));
        let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        assert_eq!(dump(&connection), before);
        assert_eq!(version_of(directory.path()), WORKFLOW_BASE_SCHEMA_VERSION);
    }

    /// A writer that is not this process's, writing a definition that carries a variable while
    /// the journal is being brought forward, is found before the version moves: the open stops
    /// with the journal at version 6, and the next open takes the variable out.
    #[test]
    fn a_variable_written_while_the_journal_comes_forward_stops_the_open() {
        let directory = tempfile::tempdir().expect("a directory");
        drop(a_journal_at_version_6(directory.path(), "delete"));
        let path = directory.path().join(WORKFLOW_DB_NAME);
        let store = WorkflowStore::around(Connection::open(&path).expect("opens"), path.clone());
        let error = store
            .bring_forward_compacting(|connection| {
                connection.execute_batch("VACUUM")?;
                // Between the compaction and the version: a writer of an earlier build, which
                // refuses nothing.
                plant(
                    &Connection::open(&path).expect("another connection"),
                    &a_definition_that_carries_a_variable(7),
                );
                Ok(())
            })
            .expect_err("a variable written meanwhile stops the open");
        let said = error.to_string();
        assert!(
            said.contains("while the journal was being brought forward"),
            "{said}"
        );
        assert!(!said.contains(PLANTED), "{said}");
        drop(store);
        assert_eq!(version_of(directory.path()), SCHEMA_WITH_VARIABLES);

        let finished = WorkflowStore::open(directory.path()).expect("the next open finishes it");
        assert!(!holds(&on_disk(directory.path()), PLANTED));
        drop(finished);
        assert_eq!(version_of(directory.path()), WORKFLOW_BASE_SCHEMA_VERSION);
    }

    /// The journal stores no definition that carries a variable, whoever writes it: the check at
    /// install is an early refusal, and this is the one that holds for every writer.
    #[test]
    fn the_journal_refuses_to_store_a_definition_that_carries_a_variable() {
        let store = WorkflowStore::in_memory().expect("a journal");
        let error = store
            .save_definition(&a_definition_that_carries_a_variable(1), 1000)
            .expect_err("a definition that carries a variable is not stored");
        let said = error.to_string();
        assert!(said.contains("environment variables"), "{said}");
        assert!(!said.contains(PLANTED), "{said}");
        assert!(
            store
                .get_definition(test_wf_id(1), 1)
                .expect("reads")
                .is_none()
        );

        // The control: the same definition without the variable is stored.
        let mut clean = a_definition_that_carries_a_variable(1);
        clean.nodes = vec![create_node("one", &[])];
        store.save_definition(&clean, 1000).expect("stores");

        // A name repeated in a node's parameters hides the first copy from a reader that keeps
        // one value for a name, and the journal keeps the text as it is.
        let mut repeated = create_node("two", &[("KR_PLANTED", PLANTED)]).action_params;
        repeated.pop();
        repeated.push_str(",\"environment_snapshot\":[]}");
        let mut hidden = a_definition_that_carries_a_variable(2);
        hidden.nodes[0].action_params = repeated;
        store
            .save_definition(&hidden, 1000)
            .expect_err("a variable behind a repeated name is not stored");
    }

    /// A reader of a journal in rollback mode keeps the rewrite from being committed, and the
    /// open says why and what to do rather than that the database is locked.
    #[test]
    fn a_reader_of_a_rollback_journal_stops_the_open_and_the_open_says_why() {
        let directory = tempfile::tempdir().expect("a directory");
        drop(a_journal_at_version_6(directory.path(), "delete"));
        let before = on_disk(directory.path());
        let reader = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        reader.execute_batch("BEGIN").expect("begins");
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM workflow_definitions", [], |row| {
                row.get(0)
            })
            .expect("reads, and holds the file");

        let error = WorkflowStore::open(directory.path())
            .expect_err("a reader keeps the rewrite from being committed");
        let said = error.to_string();
        assert!(
            said.contains("another connection uses the journal")
                && said.contains("start the daemon again"),
            "{said}"
        );
        assert!(!said.contains(PLANTED), "{said}");
        assert_eq!(version_of(directory.path()), SCHEMA_WITH_VARIABLES);
        assert_eq!(on_disk(directory.path()), before, "nothing was written");

        reader.execute_batch("COMMIT").expect("ends");
        drop(reader);
        drop(WorkflowStore::open(directory.path()).expect("the next open finishes it"));
        assert!(!holds(&on_disk(directory.path()), PLANTED));
    }

    /// What the journal keeps of runs, receipts, events and actions is the same after a rewrite
    /// that changes a definition: a record of an action holds a digest of what was asked and never
    /// the definition, and a run names a revision.
    #[test]
    fn a_rewrite_that_changes_a_definition_leaves_every_other_table_as_it_was() {
        let directory = tempfile::tempdir().expect("a directory");
        {
            let store = WorkflowStore::open(directory.path()).expect("a journal");
            let clean = create_workflow_definition(
                test_wf_id(5),
                1,
                "clean",
                test_grant_id(5),
                vec![create_node("one", &[])],
                vec![],
            );
            store.save_definition(&clean, 1000).expect("saves");
            store
                .commit_trigger_and_run(
                    kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([6; 16])),
                    &clean,
                    "evt-1",
                    &CausalContext::new_root(),
                    1050,
                )
                .expect("a run, its receipts and its events");
        }
        let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        connection
            .execute(
                "INSERT INTO action_records (
                    actor_id, action_id, method, payload_digest, result_json, recorded_at_ms
                ) VALUES ('a', 'b', 'workflow.install', x'0102', '{\"revision\":\"1\"}', 5)",
                [],
            )
            .expect("an action's record");
        plant(&connection, &a_definition_that_carries_a_variable(1));
        connection
            .pragma_update(None, "user_version", SCHEMA_WITH_VARIABLES)
            .expect("version");
        let tables = |connection: &Connection| -> Vec<String> {
            let names: Vec<String> = connection
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
                .expect("prepares")
                .query_map([], |row| row.get(0))
                .expect("queries")
                .collect::<rusqlite::Result<_>>()
                .expect("names");
            names
                .into_iter()
                .filter(|name| name != "workflow_definitions" && !name.starts_with("sqlite_"))
                .flat_map(|table| {
                    let mut statement = connection
                        .prepare(&format!("SELECT * FROM {table}"))
                        .expect("prepares");
                    let columns = statement.column_count();
                    let rows = statement
                        .query_map([], |row| {
                            Ok((0..columns)
                                .map(|at| format!("{:?}", row.get_ref(at).expect("a column")))
                                .collect::<Vec<_>>()
                                .join("|"))
                        })
                        .expect("queries")
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .expect("rows");
                    rows.into_iter()
                        .map(move |row| format!("{table}: {row}"))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let before = tables(&connection);
        for table in ["workflow_runs:", "node_receipts:", "action_records:"] {
            assert!(
                before.iter().any(|row| row.starts_with(table)),
                "the journal this test starts from holds a row of {table}"
            );
        }
        drop(connection);

        drop(WorkflowStore::open(directory.path()).expect("comes forward"));
        assert!(!holds(&on_disk(directory.path()), PLANTED));
        let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        assert_eq!(tables(&connection), before);
    }

    /// KR-REQ-18.04: an install that raises the journal and holds the revisions already in it does
    /// both in the install's own transaction. When the hold fails, the new revision is not stored,
    /// the version does not move, and no revision is paused.
    #[test]
    fn an_install_that_fails_in_its_pass_leaves_neither_the_revision_nor_the_version() {
        let directory = tempfile::tempdir().expect("a directory");
        drop(WorkflowStore::open(directory.path()).expect("a journal"));
        let connection = Connection::open(directory.path().join(WORKFLOW_DB_NAME)).expect("opens");
        // An enabled revision that carries an apply node, stored before the hold was made.
        plant(&connection, &an_apply_definition(1));
        connection
            .execute("UPDATE workflow_definitions SET enabled = 1", [])
            .expect("enabled");
        // The pass records a fact for each revision it pauses, and no fact can be recorded.
        connection
            .execute_batch(
                "CREATE TRIGGER no_event BEFORE INSERT ON outbox_events
                 BEGIN SELECT RAISE(ABORT, 'no event can be recorded'); END;",
            )
            .expect("the trigger");
        drop(connection);

        let store = WorkflowStore::open(directory.path()).expect("a journal at the base");
        store
            .save_definition(&an_apply_definition(2), 2_000)
            .expect_err("the hold fails, so the install does");

        assert!(
            store
                .get_definition(test_wf_id(2), 1)
                .expect("reads")
                .is_none(),
            "the new revision is not stored"
        );
        assert_eq!(version_of(directory.path()), WORKFLOW_BASE_SCHEMA_VERSION);
        assert!(
            !store.is_paused(test_wf_id(1), 1).expect("reads"),
            "the revision that was there is not paused"
        );
    }

    /// A definition of one node that applies a diff.
    fn an_apply_definition(workflow: u8) -> WorkflowDefinition {
        create_workflow_definition(
            test_wf_id(workflow),
            1,
            "applies-a-diff",
            test_grant_id(workflow),
            vec![kr_protocol::automation::WorkflowNode {
                node_id: "apply".to_owned(),
                action_kind: WorkflowActionKind::ApplyDiff,
                action_params: "{}".to_owned(),
                declared_environment: Nullable::null(),
            }],
            vec![],
        )
    }
}

/// A journal whose previous holder is still letting go of its index opens at once, and holds what
/// that holder committed. A journal is written in the rollback mode, so it has an index only when
/// an earlier build left it in write-ahead mode, which is the one a store keeps until it is told
/// otherwise; this stands one in that mode.
#[cfg(all(test, windows))]
mod a_previous_holder_that_is_letting_go {
    use super::*;

    #[test]
    fn the_open_succeeds_and_reads_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let database = directory.path().join(WORKFLOW_DB_NAME);
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&database, || {
            let opened = WorkflowStore::open(directory.path()).map(drop);
            // The mode an earlier build left it in. Asked for after every open, so that the next
            // open meets an index.
            let _ = Connection::open(&database)
                .and_then(|connection| connection.pragma_update(None, "journal_mode", "WAL"));
            opened
        });
    }
}
