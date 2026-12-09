//! The inventory of the protocol's numbered fields.
//!
//! A field is numbered when its type is one of the protocol's counter types, when the schema
//! declares it with the plain integer type (`integer`, of any width, whether it names the type or
//! a definition that is one), or when it is a `U64` whose
//! name says it counts or orders something (`revision`, `cursor`, `sequence`, and so on) or is in
//! [`NAMED_PLAIN_FIELDS`]. Every such field is a place where a host may give a reader a number, and
//! each has to be given a class by a person: the tool that turns the number back when a reader
//! sends it (an offset, an equality token or a log), or the reason the number is kept as it is, or
//! what is not yet known about it and which numbering work finds out.
//!
//! The list of fields is read from the generated schema, so a new numbered field fails the case
//! that holds this table to the schema until a row names it. Only tests read the table.
//!
//! The inventory is complete for the counter types and for the fields of the plain integer type.
//! `U64` is the type of sizes, limits, durations and counts alike, so it is closed by a list: a
//! `U64` field is found by its name or by [`NAMED_PLAIN_FIELDS`] and has a row, or it is in
//! [`UNCLASSED_U64_FIELDS`] until a person decides what it is. A `U64` field in neither fails the
//! case that holds the table to the schema, so a count with another name cannot be left out by
//! not being noticed.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::Domain;

/// The numbering work that builds the tool for a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// Item revisions and tokens.
    ItemRevisions,
    /// Change-set versions, reviews and the stored version fields.
    ChangeSetVersions,
    /// The attention change log's visit cursors.
    ChangeLog,
    /// The numbering of a session's output: positions, ordinals and counters, and the offsets of the
    /// log views. It also holds the rows whose class is not known that count with them: the numbers
    /// of drafts, receipts, frames, notifications, alerts, attention gaps and worker statements
    /// ([`PENDING_WORKER_ROWS`]).
    WorkerNumbering,
    /// The omission counts a device that has a history bound reads: how many entries or items the
    /// reader's own history filter withheld.
    OmissionCounts,
}

/// What a change-set version field is, so that the door that turns it back knows what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionForm {
    /// A number a request carries, which the host turns back from the device's numbers.
    Input,
    /// The version's own number in a record that describes that version.
    Own,
    /// The number a request carried, in the answer to it.
    Echo,
    /// The current or acknowledged version of a review's subject, in the caller's numbers.
    Review,
    /// A version a record stores that may be absent.
    NullableStored,
    /// A version a record always stores.
    RequiredStored,
}

/// What is done with a numbered field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// An ordered number: a keyed offset that is added to the sequence's own positions.
    Offset(Domain),
    /// A number that is only compared: an equality token.
    Token(Domain),
    /// A number of a log recorded out of date order: the log's own ranks.
    Log,
    /// A version of a change set, with its form.
    Version(VersionForm),
    /// A number that is kept as it is, with why that holds and who can read it.
    Kept {
        /// Why no session date reaches the number. It says which proof holds and names the places
        /// that write and read the number where the proof rests on them. The proofs are: the number
        /// counts only its own object's changes and its reader may see each one; it is environment
        /// state that no session date reaches, with the named limit where it is one; no device
        /// reads it, which [`Class::Kept::unread_holders`] holds for the types and the reason
        /// holds for the other ways a number leaves the host (the text of a refusal, a copy into
        /// another field, a log line, a terminal session's output, an export or an archive); or
        /// only a caller whose history reaches every moment, or the whole session, is shown it and
        /// it counts nothing outside what that caller reaches.
        reason: &'static str,
        /// Who can read it, from the method table and the places that use the type.
        readers: &'static str,
        /// The types that directly hold the rows of this group, none of which a device reads: every
        /// row of the group is held by one of them. The case that holds the table to the roots of
        /// the schema proves that no root a device may read reaches them, by a reference of any
        /// depth: every root of the schema is one a device may read unless [`ALLOWED_ROOTS`] names
        /// it with its reason. It proves the types only.
        unread_holders: &'static [&'static str],
    },
    /// A number whose class is not known yet, with what is not known.
    Pending(&'static str),
}

/// One class and the fields that have it.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    /// What is done with every field of the group.
    pub class: Class,
    /// The work that builds it, or none for a number that is kept.
    pub owner: Option<Owner>,
    /// The fields, each as `Type.member`, with the members of a nested object after the type.
    pub fields: &'static [&'static str],
    /// The types the fields hold in the schema, as the finder reads them: a numbered type,
    /// `integer` for a plain integer, `U64` for a counter named for what it counts, and the name
    /// of a definition a field refers to. A member that several variants of an enum share holds
    /// the types of all of them.
    pub types: &'static [&'static str],
}

/// A place in the host's code, outside the generated schema, that keeps or compares a number.
#[derive(Clone, Copy, Debug)]
pub struct Site {
    /// The file, relative to the workspace.
    pub file: &'static str,
    /// Text the file holds at the place.
    pub needle: &'static str,
    /// What is done with the number there.
    pub class: Class,
    /// The work that builds the tool for it, or none for a number that is kept.
    pub owner: Option<Owner>,
    /// What the place does.
    pub note: &'static str,
}

/// The roots of the schema that a device may not read, each with who reads it and why no device
/// does. Every other root of the schema is one a device may read, so a type named in
/// [`Class::Kept::unread_holders`] has to be reached by none of them. A root here that reaches no
/// such type fails the case that holds the table to the roots.
pub const ALLOWED_ROOTS: &[(&str, &str)] = &[
    (
        "action_observation",
        "the late observation the worker writes to its own journal: only that journal reads it, and no method result or notification holds it",
    ),
    (
        "bridge_frame",
        "the frame on a bridge's standard input and output, which carries the daemon's control frames between the daemon and the helper it starts: the daemon and that helper read it, and a device does not read a helper's standard streams",
    ),
    (
        "control_frame",
        "the frames of an authorised control stream: the daemon and a worker read the variants that hold the description facts and the local-access statements on their own connections, and the proxy relays only responses and notifications to a device",
    ),
    (
        "description_event",
        "one semantic event of a session, which the worker records in its description facts: the daemon reads the events inside the facts on its descriptions connection to the worker, and no device is sent the event itself",
    ),
    (
        "description_facts",
        "the worker's description facts: the daemon reads them on its descriptions connection to the worker, which the worker checks, and no device is sent them",
    ),
    (
        "description_facts_page",
        "the worker's answer to the daemon's request for description facts: the daemon reads it on that connection and no device is sent it",
    ),
    (
        "description_facts_request",
        "the daemon's request for description facts: the worker reads it on the daemon's descriptions connection and no device sends or reads it",
    ),
];

/// The pattern the schema gives every counter, which is how a numbered type is found.
pub const COUNTER_PATTERN: &str = "^(0|[1-9][0-9]*)$";

/// The type a schema gives a plain integer field of a fixed width (`uint8` to `uint64`).
pub const PLAIN_INTEGER: &str = "integer";

/// The name of the schema's wider counter type, which also holds sizes, limits, durations and
/// counts that are not numbers a reader is shown a position by.
pub const WIDE_COUNTER: &str = "U64";

/// The fields of the wider counter type that are not rows and that no person has classed yet. A
/// field leaves this list when it gets a row, and a new field of that type is neither a row nor
/// in this list until a person puts it in one of them.
pub const UNCLASSED_U64_FIELDS: &[&str] = &[
    "AdapterFailure.count",
    "AdmittedComponent.bytes",
    "AttachmentContribution.max_byte_len",
    "AttachmentContribution.max_count",
    "AttachmentHandle.byte_len",
    "AttachmentPreview.height",
    "AttachmentPreview.source_height",
    "AttachmentPreview.source_width",
    "AttachmentPreview.width",
    "AttachmentViewportParams.column",
    "AttachmentViewportResult.column",
    "AttentionReadParams.max_items",
    "AttentionSourcePage.built_at_boot_ms",
    "AttentionSourcesRequest.max_records",
    "AttentionSourcesRequest.wait_ms",
    "AttentionTextAnswer.release_until_boot_ms",
    "BackupBundleWriteResult.retry_after_seconds",
    "BackupEnableResult.retry_after_seconds",
    "BackupReadParams.length",
    "BackupReadResult.retry_after_seconds",
    "BackupStorageState.allowance_bytes",
    "BackupStorageState.daily_snapshots",
    "BackupStorageState.deleted_still_charged_bytes",
    "BackupStorageState.held_bytes",
    "BindingFacts.attempt",
    "BindingFacts.byte_len",
    "BridgeHelloAck.max_frame_len",
    "BridgeVerification.max_frame_len",
    "CaptureCount.binary",
    "CaptureCount.byte_len",
    "CaptureCount.total",
    "CapturedPath.byte_len",
    "CatalogueBudgets.metadata_bytes",
    "CatalogueBudgets.metadata_entries",
    "CatalogueBudgets.payload_cache_bytes",
    "CatalogueBudgets.retained_metadata_bytes",
    "CatalogueSummary.entries",
    "CatalogueSyncResult.entries",
    "CatalogueSyncResult.mirrored_payloads",
    "CausalBudgetSummary.created_sessions",
    "CausalBudgetSummary.depth",
    "CausalBudgetSummary.elapsed_lifetime_ms",
    "CausalBudgetSummary.managed_spend",
    "CausalBudgetSummary.max_actions",
    "CausalBudgetSummary.max_depth",
    "CausalBudgetSummary.max_lifetime_ms",
    "CausalBudgetSummary.max_managed_spend",
    "CausalBudgetSummary.max_runs",
    "CausalBudgetSummary.max_sessions",
    "CausalBudgetSummary.total_actions",
    "CausalBudgetSummary.total_runs",
    "CellRun.cells",
    "CellRun.column",
    "ChangeSetVersionRecord.omitted_exclusions",
    "ChunkDescriptor.byte_len",
    "ChunkLayout.chunk_count",
    "ChunkLayout.chunk_len",
    "ChunkLayout.last_chunk_len",
    "ClosureRecord.root_exit_code",
    "DecodingTrust.max_decisions",
    "DeliveryDestinationRemoveResult.fenced",
    "DeliveryDestinationRemoveResult.revoked",
    "DeliveryDestinationRemoveResult.unresolved",
    "DescriptionFactsRequest.wait_ms",
    "DescriptionSetup.asset_bytes",
    "DescriptionSetup.fetched_bytes",
    "DesktopContext.uid",
    "DiffEntry.byte_len",
    "DiffReadResult.omitted_entries",
    "Dimensions.columns",
    "Dimensions.rows",
    "DownloadBeginResult.byte_len",
    "DownloadPlacement.byte_len",
    "DraftReadFile.byte_len",
    "EditorBusyEvent.released_input_bytes",
    "EncryptedObjectRef.encrypted_len",
    "EnvelopeRouting.size_bucket_bytes",
    "EnvironmentSummary.live_sessions",
    "EvidenceGap.carried_pending",
    "EvidenceGap.fenced_rich_operations",
    "EvidenceGap.native_requests",
    "EvidenceGap.native_responses",
    "ExecutionReceipt.exit_status",
    "FenceEvidence.omitted",
    "FenceEvidence.remaining",
    "FilesystemIdentity.device",
    "FilesystemIdentity.file_id",
    "ForwardedLease.deadline_boot_ms",
    "ForwardedMutation.accepted_deadline_boot_ms",
    "ForwardedRequest.authority_deadline_boot_ms",
    "HistoryPageParams.max_bytes",
    "HostInfoResult.live_sessions",
    "HostInfoResult.session_limit",
    "HostSearchPathReportResult.dropped",
    "HostSearchPathReportResult.kept",
    "HostStopResult.pid",
    "HostStopResult.unsettled",
    "HostUpdateHandoverResult.pid",
    "HyperlinkRange.end_column",
    "HyperlinkRange.start_column",
    "InclusionPreview.omitted_entries",
    "InclusionPreview.unknown_content",
    "InputAck.fenced_bytes",
    "InputAcquireResult.discarded_bytes",
    "InputBarrier.count",
    "InputLaneReady.bytes",
    "InputLeaseResult.fenced_bytes",
    "InputWindow.bytes",
    "InputWriteResult.forwarded_bytes",
    "InputWriteResult.held_prefix_bytes",
    "InsertionBegin.attempt",
    "InsertionBegin.deadline_boot_ms",
    "InsertionBegin.max_count",
    "InsertionReport.attempt",
    "KeyQueueSnapshot.pending_bytes",
    "KeyQueueSnapshot.queued_keys",
    "KittyKeyboardState.flags",
    "KittyKeyboardState.stack",
    "LaneCredit.bytes",
    "LaneEnded.fenced_bytes",
    "LaneWindow.bytes",
    "LiveReleaseSummary.live_bindings",
    "LocalBound.until.boot_deadline_ms",
    "LocalBound.until.utc_deadline_ms",
    "LocalPeer.gid",
    "LocalPeer.pid",
    "LocalPeer.uid",
    "MailAccount.port",
    "MarginState.bottom",
    "MarginState.left",
    "MarginState.right",
    "MarginState.top",
    "MaterialisationRecord.paths_written",
    "ObservedPath.byte_len",
    "ObservedPath.device",
    "ObservedPath.file_id",
    "ObservedPath.written_at_nanos",
    "OfferSourceAnswer.byte_len",
    "OfferSourceAnswer.device",
    "OfferSourceAnswer.file_id",
    "OrganisationPolicyPayload.audit_retention_days",
    "OutputReference.byte_len",
    "ParseFault.count",
    "PasteBegin.attempt",
    "PasteBegin.deadline_boot_ms",
    "PasteBegin.group",
    "PasteFile.byte_len",
    "PasteReport.attempt",
    "PasteReport.group",
    "PluginRemoveResult.affected_bindings",
    "PluginRuntimeUnavailable.retry_after_ms",
    "PluginSummary.live_bindings",
    "PreviewCount.byte_len",
    "PreviewCount.included",
    "PreviewCount.total",
    "PreviewEntry.byte_len",
    "PrivacyOutstanding.count",
    "PrivacySessionStanding.outstanding",
    "ProcessStartIdentity.pid",
    "ProcessStartIdentity.start_value",
    "ProjectOperationCancelResult.stopped_processes",
    "ProjectSummary.workspace_count",
    "ProjectedCursor.column",
    "ProjectedCursor.row",
    "ProjectedCursor.style",
    "ProjectedKeyboard.modify_other_keys",
    "ProjectedMode.mode",
    "ProjectedViewport.columns",
    "ProjectedViewport.left_column",
    "ProjectedViewport.rows",
    "ProjectionDelta.tab_stops",
    "ProjectionSnapshot.tab_stops",
    "PushRatePolicy.burst",
    "PushRatePolicy.sustained_per_hour",
    "PushSuppression.suppressed_count",
    "QuietHours.end_minute",
    "QuietHours.start_minute",
    "QuietItem.byte_len",
    "ReceiveLimits.max_attachment_frame_len",
    "ReceiveLimits.max_control_frame_len",
    "ReceiveLimits.max_input_frame_len",
    "ReceiveLimits.max_outstanding_mutations",
    "ReceiveLimits.max_send_queue_bytes",
    "ReconnectTime.count",
    "ReconnectTime.longest_ms",
    "ReconnectTime.total_ms",
    "RelayConsumptionAck.bytes_recorded",
    "RelayConsumptionReceipt.bytes_consumed",
    "RelayGrace.byte_ceiling",
    "RelayLease.byte_ceiling",
    "RelayLeaseAck.bytes_consumed",
    "RelayLeaseAck.bytes_remaining",
    "RelayLeaseAck.grace_remaining_ms",
    "ReportCase.duration_ms",
    "ReportReading.cases_omitted",
    "ReportTotals.errored",
    "ReportTotals.failed",
    "ReportTotals.flaky",
    "ReportTotals.passed",
    "ReportTotals.skipped",
    "ReportTotals.tests",
    "ReviewReadParams.max_reviews",
    "RevocationBarrier.workers_total",
    "RevocationCompletion.pending.pending_workers",
    "RevocationResult.revoked_grants_total",
    "RootCommandBlockParams.exit_status",
    "RootCommandBlockResult.retained",
    "RootEofDetachResult.discarded_input_bytes",
    "SavedCursorState.column",
    "SavedCursorState.row",
    "SavedCursorState.style",
    "SealedSyncObject.size_bucket_bytes",
    "SearchPathRecord.age_seconds",
    "SemanticContinuation.bytes",
    "SemanticContinuation.limit_value",
    "SessionCommandResultParams.serial",
    "SessionCommandResultResult.exit_status",
    "SessionCommandResultResult.serial",
    "SessionDescribeResult.cadence_ms",
    "SessionDescribeResult.queued_age_ms",
    "SessionDetachResult.fenced_bytes",
    "SessionDetachResult.remaining",
    "SessionEventNotice.command_completed.exit_status",
    "SessionProcessesResult.omitted",
    "SessionReadResult.outstanding_launches",
    "SessionSummary.attachment_count",
    "SleepInhibitionState.pending_requests",
    "SleepInhibitionState.sessions_with_work",
    "StartDirectoryIdentity.device",
    "StartDirectoryIdentity.file_id",
    "TestReport.output_bytes",
    "TestReportsResult.omitted",
    "TimeAdapterReading.estimated_error_us",
    "TimeAdapterReading.uncertainty_us",
    "TimeCheckpoint.continuous_ms",
    "TranscriptFragment.end_ms",
    "TranscriptFragment.start_ms",
    "TreeSummary.deleted_paths",
    "TreeSummary.from_git_objects",
    "TreeSummary.from_working_tree",
    "TreeSummary.total_bytes",
    "TreeSummary.total_paths",
    "UploadBeginParams.declared_byte_len",
    "UploadBeginResult.staged_byte_len",
    "UploadBeginResult.staged_byte_limit",
    "UploadCancelResult.released_byte_len",
    "UploadChunkResult.received_byte_len",
    "UploadFinishParams.declared_byte_len",
    "UploadStatusResult.received_byte_len",
    "VisitChangedParams.max_changes",
    "VoiceRate.minor_units_per_second",
    "VoiceStartParams.reasoning_budget_minor",
    "WorkerAdapterCount.count",
    "WorkerBarrier.names_pending",
    "WorkerBarrier.omitted_actions",
    "WorkerBarrier.possibly_executed_total",
    "WorkerBarrier.rejected_actions_total",
    "WorkerFaultCount.count",
    "WorkerLaunchSpec.start_not_after_boot_ms",
    "WorkflowDeadlines.action_wait_ms",
    "WorkflowDeadlines.run_deadline_ms",
    "WorkflowRunResult.depth",
    "WorkflowRunSummary.depth",
];

/// The types that are counters and are numbered: every field of these types has a row.
pub const NUMBERED_TYPES: &[&str] = &[
    "AgentBindingRevision",
    "AttachmentOrdinal",
    "AuthorityRevision",
    "BackupGeneration",
    "BackupWriterRevision",
    "BootEpoch",
    "CapabilityRevision",
    "ChangeSetVersion",
    "ClockEpoch",
    "ControllerGeneration",
    "CwdRevision",
    "DeviceKeyRevision",
    "DisplayNumber",
    "DraftRevision",
    "EditorBufferRevision",
    "EventSequence",
    "GatewayConnectionId",
    "GeometryEpoch",
    "InputLeaseEpoch",
    "InputSequence",
    "MethodTableVersion",
    "OrganisationPolicyRevision",
    "PairingEventSequence",
    "PairingSequence",
    "PolicyKeyRevision",
    "PromptGeneration",
    "PushSenderRevision",
    "QuestionRevision",
    "ReaderRevision",
    "RelayLeaseRevision",
    "RelayReceiptSequence",
    "RelayRegistrationRevision",
    "RepositoryGeneration",
    "RequestId",
    "SessionEpoch",
    "SourceGeneration",
    "StreamCursor",
    "SyncKeyEpoch",
    "SyncKeyRecordRevision",
];

/// The counter types that are set aside, with why: a field of one is listed only when its name is
/// one of [`PLAIN_NAME_PARTS`] or it is in [`NAMED_PLAIN_FIELDS`]. A field of the plain integer
/// type is listed whatever its name.
pub const NOT_COUNTERS: &[(&str, &str)] = &[
    (
        "U64",
        "the plain integer: most of its fields are sizes, limits and counts of things",
    ),
    ("TimestampMs", "a date, which says when and not how many"),
    ("DurationMs", "a span, which says how long and not how many"),
];

/// Records whose members are numbers: every field of one of these types has a row too.
pub const COMPOSITES: &[&str] = &["VersionRef"];

/// A plain integer field whose name holds one of these says it counts or orders something.
pub const PLAIN_NAME_PARTS: &[&str] = &[
    "revision",
    "version",
    "generation",
    "sequence",
    "cursor",
    "epoch",
    "ordinal",
    "offset",
    "index",
    "snapshot_id",
    "node",
    "seq",
];

/// `U64` fields that count something and have none of those names in theirs.
pub const NAMED_PLAIN_FIELDS: &[&str] = &[
    "AgentSnapshotEntry.omitted_text_bytes",
    "AgentSnapshotResult.withheld_entries",
    "AttentionApprovalSlice.head",
    "AttentionHostSlice.head",
    "AttentionItem.occurrences",
    "AttentionQuestionSlice.head",
    "AttentionReadResult.dropped",
    "AttentionReceiptRange.from",
    "AttentionReceiptRange.to",
    "AttentionReceiptRecord.occurrence",
    "AttentionReceiptSlice.head",
    "AttentionReceiptSlice.recorded",
    "AttentionReceiptSlice.through",
    "AttentionSourcePage.output_floor",
    "AttentionSourcesRequest.approvals_after",
    "AttentionSourcesRequest.host_events_after",
    "AttentionSourcesRequest.questions_after",
    "AttentionSourcesRequest.receipts_after",
    "ChangeSetVersionRecord.omitted_changes",
    "DescriptionFactsRequest.after",
    "FrameId.round",
    "HyperlinkRange.row",
    "ProjectedRow.row",
    "ProjectedViewport.screen_top_row",
    "ProjectedViewport.top_row",
    "ProjectionDelta.oldest_retained_row",
    "ProjectionRowPage.oldest_retained_row",
    "ProjectionSnapshot.oldest_retained_row",
    "ViewportPosition.above",
    "ViewportPosition.line",
    "ViewportPosition.row",
    "VoiceWithheld.count",
];

/// The rows whose class is not known and which the omission work finds out.
pub const PENDING_OMISSION_ROWS: &[&str] = &[
    "AgentSnapshotResult.withheld_entries",
    "AttentionReadResult.dropped",
    "VoiceWithheld.count",
];

/// The rows whose class is not known and which the worker numbering work finds out: the numbers of a
/// session's output and of the drafts, receipts, frames, notifications, alerts, attention gaps and
/// worker statements that count with it.
pub const PENDING_WORKER_ROWS: &[&str] = &[
    "AgentDraftAddAttachmentParams.expected_revision",
    "AgentInstanceEvent.sequence",
    "AgentInstanceList.sequence",
    "AttachmentViewportResult.window_revision",
    "AttentionApprovalRecord.sequence",
    "AttentionApprovalSlice.head",
    "AttentionBarrier.sequence",
    "AttentionBarrierAcknowledged.sequence",
    "AttentionGap.from_sequence",
    "AttentionGap.to_sequence",
    "AttentionHostRecord.sequence",
    "AttentionHostSlice.head",
    "AttentionQuestionRecord.sequence",
    "AttentionQuestionSlice.head",
    "AttentionReceiptRange.from",
    "AttentionReceiptRange.to",
    "AttentionReceiptRecord.cursor",
    "AttentionReceiptRecord.occurrence",
    "AttentionReceiptSlice.head",
    "AttentionReceiptSlice.recorded",
    "AttentionReceiptSlice.through",
    "AttentionRecordRef.sequence",
    "AttentionRecordText.sequence",
    "AttentionSourcesRequest.approvals_after",
    "AttentionSourcesRequest.host_events_after",
    "AttentionSourcesRequest.questions_after",
    "AttentionSourcesRequest.receipts_after",
    "CommandBackend.prompt_generation",
    "DecoderLedgerEntry.source_generation",
    "DownstreamRequestId.connection",
    "DraftDiscardParams.expected_revision",
    "DraftFacts.revision",
    "DraftReadResult.revision",
    "DraftRecord.revision",
    "DraftUpdateParams.expected_revision",
    "EditorFence.prompt_generation",
    "EditorFence.reader_revision",
    "EditorState.buffer_revision",
    "FenceAcknowledgement.cwd_revision",
    "FenceAcknowledgement.prompt_generation",
    "FenceAcknowledgement.reader_revision",
    "FrameId.revision",
    "FrameId.round",
    "HyperlinkRange.row",
    "InputAck.accepted_through",
    "InputAck.sequence",
    "InputAck.through",
    "InputFrame.sequence",
    "InputLeaseState.next_sequence",
    "InputPastePathParams.binding_occurrence",
    "InputPastePathParams.next_sequence",
    "InputPastePathParams.shown_revision",
    "InputPastePathResult.draft_revision",
    "InputPasteReadResult.revision",
    "InputWriteParams.sequence",
    "InputWriteResult.sequence",
    "LaunchEditor.buffer_revision",
    "LaunchEditor.cwd_revision",
    "LaunchEditor.prompt_generation",
    "Notification.sequence",
    "PasteAction.binding_occurrence",
    "PasteAction.shown_revision",
    "PasteBegin.binding_occurrence",
    "PasteBegin.shown_revision",
    "PasteFile.binding_occurrence",
    "PasteProof.draft_revision",
    "PasteReport.binding_occurrence",
    "PasteReport.shown_revision",
    "PasteReported.draft_revision",
    "PendingResource.source_generation",
    "PluginAdmissionsAck.report_seq",
    "ProjectedRow.row",
    "ProjectedViewport.screen_top_row",
    "ProjectedViewport.top_row",
    "ProjectionDelta.oldest_retained_row",
    "ProjectionReset.window_revision",
    "ProjectionRowPage.oldest_retained_row",
    "ProjectionSnapshot.oldest_retained_row",
    "ProjectionSnapshot.window_revision",
    "Receipt.revision",
    "RootCommandAcceptedParams.prompt_generation",
    "RootCommandBlockParams.cwd_revision",
    "RootCommandBlockParams.prompt_generation",
    "RootCommandBlockResult.prompt_generation",
    "RootCommandResolveParams.cwd_revision",
    "RootCommandResolveParams.prompt_generation",
    "RootEditorEnterParams.cwd_revision",
    "RootEditorEnterParams.prompt_generation",
    "RootEditorEnterParams.reader_revision",
    "RootEditorFenceParams.prompt_generation",
    "RootEditorFenceParams.reader_revision",
    "RootEditorLeaveParams.prompt_generation",
    "RootEditorLeaveParams.reader_revision",
    "RootEofDetachParams.prompt_generation",
    "ShellLaunchParams.expected_buffer_revision",
    "ShellLaunchParams.expected_prompt_generation",
    "ShellLaunchResult.buffer_revision",
    "ShellLaunchResult.prompt_generation",
    "ViewportPosition.above",
    "ViewportPosition.line",
    "ViewportPosition.row",
    "WorkflowAlert.sequence",
];

/// The rows whose class is not known, by the work that finds it out. Only these owners may hold a
/// row of that kind: a row leaves its list only by an edit of it.
pub const PENDING_ROWS: &[(Owner, &[&str])] = &[
    (Owner::WorkerNumbering, PENDING_WORKER_ROWS),
    (Owner::OmissionCounts, PENDING_OMISSION_ROWS),
];

/// The sites that are not fields of the schema.
pub const SITES: &[Site] = &[
    Site {
        file: "crates/kr-controller/src/transfer.rs",
        needle: "mutation.target.agent_binding_revision",
        class: Class::Token(Domain::Binding),
        owner: Some(Owner::WorkerNumbering),
        note: "the daemon's draft path reads the binding revision the target names and compares it with the draft's own; it keeps the device's own number, so it works with tokens from one key",
    },
    Site {
        file: "crates/kr-controller/src/transfer.rs",
        needle: "fn prompted_draft",
        class: Class::Token(Domain::Binding),
        owner: Some(Owner::WorkerNumbering),
        note: "the draft a prompt names is read for the binding revision it was made under",
    },
    Site {
        file: "crates/kr-transfer/src/store.rs",
        needle: "draft.agent_binding_revision != Some(binding_revision)",
        class: Class::Token(Domain::Binding),
        owner: Some(Owner::WorkerNumbering),
        note: "a draft made under another grant's binding revision is refused: the stored number is the device's own, compared with the number the prompt names",
    },
];

/// The table: one row group for each class.
pub const TABLE: &[Group] = &[
    // binding
    Group {
        class: Class::Token(Domain::Binding),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "ActionTarget.agent_binding_revision",
            "ActionToken.binding_revision",
            "ActionTokenClaim.binding_revision",
            "AgentBindingState.binding_revision",
            "AgentMutationResult.binding_revision",
            "AgentMutationTarget.binding_revision",
            "AgentResourceEvent.binding_revision",
            "AgentSnapshotEntry.binding_revision",
            "InstanceCapabilityIdentity.binding_revision",
            "QuestionSource.agent_binding_revision",
        ],
        types: &["AgentBindingRevision"],
    },
    // capability
    Group {
        class: Class::Token(Domain::Capability),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "CapabilityRecord.revision",
            "InstanceCapabilityRecord.revision",
        ],
        types: &["CapabilityRevision"],
    },
    // evidence
    Group {
        class: Class::Kept {
            reason: "the revision of an installation's capability evidence: it follows the installation's own generation, which no session date reaches",
            readers: "local callers and paired devices through the plugin capability reads, which the method table marks history_filter not_applicable",
            unread_holders: &[],
        },
        owner: None,
        fields: &["PluginCapabilityEvidence.revision"],
        types: &["CapabilityRevision"],
    },
    // attachment
    Group {
        class: Class::Offset(Domain::Attachment),
        owner: Some(Owner::WorkerNumbering),
        fields: &["AttachmentSummary.ordinal"],
        types: &["AttachmentOrdinal"],
    },
    // output
    Group {
        class: Class::Offset(Domain::Output),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AttentionSourcePage.output_floor",
            "EventsSnapshotResult.cursor",
            "EventsSnapshotResult.oldest_retained_cursor",
            "EventsSubscribeParams.from_cursor",
            "EventsSubscribeResult.from_cursor",
            "EventsSubscribeResult.oldest_retained_cursor",
            "HistoryGap.from_cursor",
            "HistoryGap.to_cursor",
            "HistoryPageParams.from_cursor",
            "HistoryPageResult.from_cursor",
            "HistoryPageResult.next_cursor",
            "HistoryPageResult.oldest_retained_cursor",
            "HistoryTimesParams.from_cursor",
            "HistoryTimesParams.to_cursor",
            "HistoryTimesResult.next_cursor",
            "LogViewState.source_offset",
            "OutputEvent.cursor",
            "OutputTime.from_cursor",
            "OutputTime.to_cursor",
            "ProjectionDelta.base_cursor",
            "ProjectionDelta.next_cursor",
            "ProjectionReset.cursor",
            "ProjectionRowPage.output_cursor",
            "ProjectionSnapshot.output_cursor",
            "ResyncRequired.cursor",
            "ResyncRequired.oldest_retained_cursor",
            "RetainedLogView.requested_offset",
            "SessionAttachResult.output_cursor",
        ],
        types: &["U64"],
    },
    // resource-sequence
    Group {
        class: Class::Offset(Domain::ResourceSequence),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentResourceEvent.parent_sequence",
            "AgentResourceEvent.sequence",
            "AgentResourceSnapshot.cursor",
        ],
        types: &["U64"],
    },
    // generation
    Group {
        class: Class::Token(Domain::Generation),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentResourceEvent.stream_generation",
            "AgentResourceSnapshot.stream_generation",
        ],
        types: &["U64"],
    },
    // projection-generation
    Group {
        class: Class::Token(Domain::ProjectionGeneration),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "ProjectionDelta.projection_generation",
            "ProjectionReset.projection_generation",
            "ProjectionRowPage.projection_generation",
            "ProjectionSnapshot.projection_generation",
        ],
        types: &["U64"],
    },
    // geometry
    Group {
        class: Class::Token(Domain::Geometry),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "GeometryState.epoch",
            "TerminalGeometryTransferParams.expected_geometry_epoch",
            "TerminalResizeParams.expected_geometry_epoch",
        ],
        types: &["GeometryEpoch"],
    },
    // input-lease
    Group {
        class: Class::Token(Domain::InputLease),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AcceptedOrigin.fenced.input_epoch",
            "EditorBusyEvent.input_epoch",
            "EditorFence.input_epoch",
            "InputAck.epoch",
            "InputAcquireParams.expected_epoch",
            "InputBarrier.epoch",
            "InputFrame.epoch",
            "InputInterruptParams.epoch",
            "InputLaneReady.epoch",
            "InputLeaseState.epoch",
            "InputPastePathParams.epoch",
            "InputReleaseParams.epoch",
            "InputWriteParams.epoch",
            "LaneCredit.epoch",
            "LaneEnded.epoch",
            "LaneWindow.epoch",
            "RootEofDetachParams.input_epoch",
        ],
        types: &["InputLeaseEpoch"],
    },
    // node
    Group {
        class: Class::Offset(Domain::Node),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentSnapshotEntry.node",
            "AgentSnapshotParams.from_node",
            "SemanticContinuation.from_node",
        ],
        types: &["U64"],
    },
    // snapshot
    Group {
        class: Class::Token(Domain::Snapshot),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentResourceSnapshot.snapshot_id",
            "AgentResourceSnapshotContinuation.snapshot_id",
        ],
        types: &["U64"],
    },
    // item-revision
    Group {
        class: Class::Token(Domain::Revision),
        owner: Some(Owner::ItemRevisions),
        fields: &["AttentionItem.revision", "AttentionItemRevision.revision"],
        types: &["U64"],
    },
    // acknowledge-revisions
    Group {
        class: Class::Kept {
            reason: "the calling actor's own acknowledgement revision after its own change: it counts what that actor acknowledged, and nobody else's acknowledgements",
            readers: "the actor that made the acknowledgement, in the answer to it",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AttentionAcknowledgeResult.revision",
            "ReviewAcknowledgeResult.revision",
            "VisitAcknowledgeResult.revision",
        ],
        types: &["U64"],
    },
    // visit-cursor
    Group {
        class: Class::Log,
        owner: Some(Owner::ChangeLog),
        fields: &[
            "ChangeSummary.from_cursor",
            "ChangeSummary.to_cursor",
            "SemanticChange.cursor",
            "VisitAcknowledgeParams.acknowledged_cursor",
            "VisitAcknowledgeResult.acknowledged_cursor",
            "VisitChangedResult.from_cursor",
            "VisitChangedResult.to_cursor",
        ],
        types: &["U64"],
    },
    // version-input
    Group {
        class: Class::Version(VersionForm::Input),
        owner: Some(Owner::ChangeSetVersions),
        fields: &[
            "ChangesetMaterializeParams.version",
            "ChangesetReadParams.version",
            "DiffApplyParams.version",
            "DiffReadParams.version",
            "RequestReviewParams.version",
            "ReviewAcknowledgeParams.version",
            "RunTestsParams.version",
            "TestReportsParams.version",
        ],
        types: &["ChangeSetVersion", "U64", "VersionRef"],
    },
    // version-own
    Group {
        class: Class::Version(VersionForm::Own),
        owner: Some(Owner::ChangeSetVersions),
        fields: &[
            "ChangeSetVersionRecord.version",
            "ChangeSetVersionSummary.version",
            "NodeOutput.version",
            "VersionRef.version",
        ],
        types: &["ChangeSetVersion", "VersionRef"],
    },
    // version-echo
    Group {
        class: Class::Version(VersionForm::Echo),
        owner: Some(Owner::ChangeSetVersions),
        fields: &[
            "DiffApplyResult.applied_version",
            "MaterialisationResult.input_version",
            "NodeOutput.applied_version",
            "TestReportsResult.version",
        ],
        types: &["VersionRef"],
    },
    // version-review
    Group {
        class: Class::Version(VersionForm::Review),
        owner: Some(Owner::ChangeSetVersions),
        fields: &[
            "ReviewState.acknowledged_version",
            "ReviewState.current_version",
        ],
        types: &["U64"],
    },
    // version-nullable
    Group {
        class: Class::Version(VersionForm::NullableStored),
        owner: Some(Owner::ChangeSetVersions),
        fields: &[
            "ChangeSetVersionSummary.derived_from",
            "DiffApplyResult.proposal_version",
            "DiffReadResult.source_version",
            "MaterialisationResult.derived_output_version",
            "MaterialisationResult.tested_version",
            "NodeOutput.proposal_version",
            "Provenance.derived_from",
            "RecoveryObjects.after_version",
            "RecoveryObjects.applied_version",
            "RecoveryObjects.before_version",
        ],
        types: &["VersionRef"],
    },
    // version-required
    Group {
        class: Class::Version(VersionForm::RequiredStored),
        owner: Some(Owner::ChangeSetVersions),
        fields: &["EvidenceReference.version", "MaterialisationRecord.version"],
        types: &["VersionRef"],
    },
    // request-id
    Group {
        class: Class::Kept {
            reason: "a request identifier, unique for the lifetime of one connection: the sender picks it and the host gives it back to that sender, so it counts nothing the host recorded",
            readers: "the connection that sent the request, and the worker the host forwarded it to",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AttentionBarrier.request_id",
            "AttentionBarrierAcknowledged.request_id",
            "AttentionSourcePage.request_id",
            "AttentionSourcesRequest.request_id",
            "AttentionTextAnswer.request_id",
            "AttentionTextRequest.request_id",
            "DescriptionFactsPage.request_id",
            "DescriptionFactsRequest.request_id",
            "DesktopChecksAnswer.request_id",
            "DesktopChecksRequest.request_id",
            "MutationRequest.request_id",
            "OfferCloseAnswer.request_id",
            "OfferCloseRequest.request_id",
            "OfferConfirmAnswer.request_id",
            "OfferConfirmRequest.request_id",
            "OfferSourceAnswer.request_id",
            "OfferSourceRequest.request_id",
            "ReceiptResponse.request_id",
            "Request.request_id",
            "Response.request_id",
        ],
        types: &["RequestId"],
    },
    // session-epoch
    Group {
        class: Class::Kept {
            reason: "fixed at 1 in protocol version 1 (the type's own text): every session holds the same value, so it counts nothing",
            readers: "every reader of a session, which sees 1",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ActionTarget.session_epoch",
            "ClosureRecord.session_epoch",
            "EnvelopePlaintext.session_epoch",
            "Question.session_epoch",
            "SessionRef.session_epoch",
            "SessionSummary.session_epoch",
            "WorkerDescriptor.session_epoch",
            "WorkerLaunchSpec.session_epoch",
            "WorkerVerifyProof.session_epoch",
        ],
        types: &["SessionEpoch"],
    },
    // workflow
    Group {
        class: Class::Kept {
            reason: "a workflow's revision or budget generation: the installer chooses the revision and the grant reaches it, and a rearm advances the generation; no session date reaches either",
            readers: "local callers, paired devices and workflows through the workflow methods (history_filter grant_lower_bound for the reads that return runs and alerts)",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AttentionAutomationSubject.workflow.revision",
            "CausalBudgetSummary.generation",
            "WorkflowAlert.revision",
            "WorkflowDefinition.revision",
            "WorkflowDefinitionSummary.revision",
            "WorkflowEnableParams.revision",
            "WorkflowEnableResult.revision",
            "WorkflowInstallParams.revision",
            "WorkflowInstallResult.revision",
            "WorkflowPauseParams.revision",
            "WorkflowPauseResult.revision",
            "WorkflowReadParams.revision",
            "WorkflowRearmParams.generation",
            "WorkflowRearmResult.generation",
            "WorkflowRunParams.revision",
            "WorkflowRunResult.revision",
            "WorkflowRunSummary.revision",
        ],
        types: &["U64"],
    },
    // workflow-alert-sequence
    Group {
        class: Class::Pending(
            "class not decided: an offset or a token, decided with the output numbers. The journal position of an alert: the automation journal gives every event of every grant the next position, so the gaps between the positions a paired device is shown count the journal events that came outside its grants",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["WorkflowAlert.sequence"],
        types: &["U64"],
    },
    // method-version
    Group {
        class: Class::Kept {
            reason: "the version of a method's schema, which a request names, a receipt echoes, a record of the worker's receipt outbox copies from the receipt and the method table lists: it is fixed by the build that wrote the request and this build implements version 1 only, so it counts nothing the host recorded",
            readers: "every caller of the methods, the owner and a paired device, the method table, and the daemon over its attention link to a session's worker, in the receipt outbox records it is sent",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "MethodEntry.version",
            "MutationRequest.method_version",
            "Receipt.method_version",
            "Request.method_version",
            "AttentionReceiptRecord.method_version",
        ],
        types: &["MethodVersion", "integer"],
    },
    // omission-counts
    Group {
        class: Class::Pending(
            "a count of what the reader's own history filter withheld inside the history its grant reaches: what a history bound cut is not counted by this release, and an earlier release still counts it; which class the count has, and how a total over answers of mixed releases reads, the omission work finds out",
        ),
        owner: Some(Owner::OmissionCounts),
        fields: &[
            "AgentSnapshotResult.withheld_entries",
            "VoiceWithheld.count",
        ],
        types: &["U64"],
    },
    // owner-state-keys
    Group {
        class: Class::Kept {
            reason: "a revision, epoch or sequence of the owner's own keys, organisation policy, pairing, synchronised collections, relay, push sender or backup (the type's own text names who advances it): it is recorded outside every session, so no session date reaches it",
            readers: "the owner and the services; paired devices and an unpaired peer in the pairing, share, preview-key and organisation answers addressed to them; a paired device that holds `host.manage` in the backup checkpoint answer",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ArchiveCheckpoint.backup_generation",
            "ArchiveDescriptor.backup_generation",
            "ArchiveManifest.backup_generation",
            "BackupBundle.write_sequence",
            "BackupBundlePlace.write_sequence",
            "BackupWriterRecordPayload.writer_revision",
            "ClientBundle.device_key_revision",
            "ClientOffer.device_key_revision",
            "CollectionKeyRecordPayload.key_epoch",
            "CollectionKeyRecordPayload.revision",
            "CollectionKeyWrapContext.key_epoch",
            "DevicePreviewKeyUpdateParams.revision",
            "DevicePreviewKeyUpdateResult.revision",
            "DirectChallenge.device_key_revision",
            "DirectRedeemProof.device_key_revision",
            "ExclusiveManagementEvent.sequence",
            "GenerationCheckpoint.backup_generation",
            "HostBundle.device_key_revision",
            "HostCheckpoint.backup_generation",
            "HostSelection.device_key_revision",
            "KeyWrapContext.backup_generation",
            "MembershipLeasePayload.key_revision",
            "MembershipPresentResult.key_revision",
            "OrganisationEnrolResult.accepted_head",
            "OrganisationEnrolmentView.accepted_head",
            "OrganisationEnrolmentView.anchor_revision",
            "OrganisationEnrolmentView.organisation_policy_revision",
            "OrganisationPolicyApplyResult.organisation_policy_revision",
            "OrganisationPolicyPayload.key_revision",
            "OrganisationPolicyPayload.policy_revision",
            "PairingSecurityEvent.sequence",
            "PolicyAuthorityHeadPayload.key_revision",
            "PolicyAuthorityLinkPayload.key_revision",
            "PolicyAuthorityLinkPayload.previous_key_revision",
            "PolicyKeyShown.revision",
            "PushDeliveryCredential.revision",
            "PushSenderRecord.revision",
            "RecoveryBundle.revision",
            "RelayConsumptionAck.next_sequence",
            "RelayConsumptionAck.recorded_through",
            "RelayConsumptionReceipt.lease_revision",
            "RelayConsumptionReceipt.sequence",
            "RelayInstanceRegistration.revision",
            "RelayLease.revision",
            "RelayLeaseAck.revision",
            "RelayLeaseRevocation.revision",
            "RendezvousMessage.bundle.sequence",
            "TransferControlPlan.to_key_revision",
        ],
        types: &[
            "BackupGeneration",
            "BackupWriterRevision",
            "DeviceKeyRevision",
            "OrganisationPolicyRevision",
            "PairingEventSequence",
            "PairingSequence",
            "PolicyKeyRevision",
            "PushSenderRevision",
            "RelayLeaseRevision",
            "RelayReceiptSequence",
            "RelayRegistrationRevision",
            "SyncKeyEpoch",
            "SyncKeyRecordRevision",
            "U64",
        ],
    },
    // authority
    Group {
        class: Class::Kept {
            reason: "the host's own authority revision, which only the host issues (the type's own text): it counts changes of grants and policy, none of which is an entry of a session's history",
            readers: "local callers, paired devices and an unpaired peer through the grant, device and organisation reads (history_filter not_applicable), and the worker in its authority frames",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ActorEnvelope.grant_revision",
            "AuthorityFeedStatus.accepted_revision",
            "AuthorityRevisionAck.revision",
            "AuthorityRevisionNotice.revision",
            "AuthorityRevisionRecord.authority_revision",
            "AuthorityRevisionRecord.previous_revision",
            "DeviceListResult.authority_revision",
            "ForwardedLease.authority_revision",
            "Grant.authority_revision",
            "GrantCreateResult.authority_revision",
            "OrganisationEnrolResult.enrolment_revision",
            "OrganisationEnrolmentView.enrolment_revision",
            "OrganisationExclusiveSetResult.authority_revision",
            "OrganisationRequirement.policy_revision",
            "RevisionReach.within.since",
            "RevocationAcknowledgement.authority_revision",
            "RevocationBarrier.authority_revision",
            "RevocationResult.authority_revision",
            "WorkerBarrier.acknowledged_revision",
        ],
        types: &["AuthorityRevision"],
    },
    // host-generations
    Group {
        class: Class::Kept {
            reason: "a count of the host's own boots, clock changes, controller starts, connector tables or catalogue resolutions: none is recorded in a session, so no session date reaches it",
            readers: "local callers, paired devices through the host selection and host info answers, and the worker",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ActionWindow.boot_epoch",
            "ActorEnvelope.controller_generation",
            "AdmittedPackage.repository_generation",
            "CataloguePinParams.generation",
            "CatalogueSummary.generation",
            "CatalogueSummary.pinned_generation",
            "CatalogueSyncResult.generation",
            "ControllerGenerationToken.generation",
            "DeclarativeTable.table_version",
            "ForwardedLease.controller_generation",
            "FrameId.generation",
            "GenerationAccepted.generation",
            "HostInfoResult.generation",
            "HostSelection.boot_epoch",
            "HostSelection.clock_epoch",
            "RichMethodTable.table_version",
            "WorkerLaunchSpec.controller_generation",
        ],
        types: &[
            "BootEpoch",
            "ClockEpoch",
            "ControllerGeneration",
            "MethodTableVersion",
            "RepositoryGeneration",
        ],
    },
    // plugin-setup
    Group {
        class: Class::Kept {
            reason: "the signed index generation and the catalogue admission revision track catalogue state, independent of session history. The host checks both against the confirmed plan before installation",
            readers: "the paired owner that requested setup, through owner.confirmation.pending",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "PluginSetupPlan.admission_revision",
            "PluginSetupPlan.generation",
        ],
        types: &["U64"],
    },
    // layout
    Group {
        class: Class::Kept {
            reason: "a position, size or count inside one payload the caller asked for (a chunk, a byte range, a duration, a number of kept generations): it is not a position in a sequence the host recorded",
            readers: "the caller that asked for the payload",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AgentSnapshotEntry.omitted_text_bytes",
            "BackupReadParams.offset",
            "CatalogueBudgets.retained_generations",
            "CatalogueSyncResult.index_bytes",
            "ChunkDescriptor.index",
            "DownloadChunkParams.index",
            "SemanticContinuation.nodes",
            "UploadChunkResult.index",
            "VoiceDelegateParams.offset_ms",
        ],
        types: &["U64"],
    },
    // format-versions
    Group {
        class: Class::Kept {
            reason: "the version or level of a stored format, of a capability's contract, of the handshake or of a package, fixed by the code that wrote it: it counts nothing the host recorded",
            readers: "whoever reads the archive, the recovery kit, the configuration, the capability record, the handshake or a package record: the owner, every peer, and a paired device for the configuration and capability answers",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ArchiveDescriptor.version",
            "ArchiveManifest.schema_version",
            "CapabilityRecord.version",
            "ConfigurationDocument.level",
            "ConfigurationDocument.version",
            "EffectiveConfiguration.schema_version",
            "PackageVersion.major",
            "PackageVersion.minor",
            "PackageVersion.patch",
            "ProtocolVersion.major",
            "ProtocolVersion.minor",
            "RecoveryBundle.schema_version",
            "RecoveryKit.profile_version",
        ],
        types: &["U64", "integer"],
    },
    // host-config
    Group {
        class: Class::Kept {
            reason: "the revision of a record of the host's own configuration (the applied configuration, the machine group, the saved launch commands), which the owner advances when it changes the record: no session records it",
            readers: "local callers and paired devices through the configuration reads (history_filter not_applicable)",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ConfigurationDocument.revision",
            "EffectiveConfiguration.revision",
            "MachineExpected.revision",
            "MachineGroup.revision",
            "ShellLaunchCommandsListResult.revision",
            "ShellLaunchCommandsRemoveParams.expected_revision",
            "ShellLaunchCommandsRemoveResult.revision",
            "ShellLaunchCommandsSaveParams.expected_revision",
            "ShellLaunchCommandsSaveResult.revision",
        ],
        types: &["U64", "integer"],
    },
    // desktop-environment
    Group {
        class: Class::Kept {
            reason: "the generation of the desktop's login session, which the platform reports: environment state that no session date reaches",
            readers: "local callers, paired devices and workflows through the desktop and capability reads",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "DesktopBinding.login_generation",
            "DesktopContext.login_generation",
            "InstanceCapabilityIdentity.desktop_generation",
        ],
        types: &["U64"],
    },
    // privacy-generation
    Group {
        class: Class::Kept {
            reason: "the environment's privacy generation (the field's own text): turning privacy mode on and turning it off each advance it, so it counts those two acts and no entry of a session",
            readers: "local callers and paired devices through the privacy state, and the worker and the daemon in the frames that compare it",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AttentionBarrier.generation",
            "AttentionSourcePage.privacy_generation",
            "AttentionSourcesRequest.recorded_generation",
            "AttentionTextAnswer.privacy_generation",
            "AttentionTextRequest.recorded_generation",
            "DescriptionFacts.generation",
            "DescriptionFactsPage.privacy_generation",
            "DescriptionFactsRequest.generation",
            "HostPrivacyState.generation",
            "PrivacyGenerationAck.generation",
            "PrivacyGenerationNotice.generation",
            "PrivacyLaunch.generation",
            "PrivacyReport.generation",
            "PrivacySession.generation",
        ],
        types: &["U64"],
    },
    // worker-statements
    Group {
        class: Class::Pending(
            "a position in the worker's own order of its statements about a session (the daemon applies a statement only when it comes after the last one it applied): a question record's sequence is copied into an event cursor and, when records are missing, into the end of an attention gap (the rows of the attention-gap group, pending too), which a caller whose history reaches every moment is shown; a host record's sequence is copied by host_event into the version of a completed turn, which is the current version of that turn's review state (a row of the version-review group) and is shown to a caller with a history bound whose history reaches the date of the record; whether a caller with a history bound is shown a number copied from any of these rows by any other path is not read, and the group is split into groups with complete reasons when it is",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AttentionApprovalRecord.sequence",
            "AttentionApprovalSlice.head",
            "AttentionBarrier.sequence",
            "AttentionBarrierAcknowledged.sequence",
            "AttentionHostRecord.sequence",
            "AttentionHostSlice.head",
            "AttentionQuestionRecord.sequence",
            "AttentionQuestionSlice.head",
            "AttentionRecordRef.sequence",
            "AttentionRecordText.sequence",
            "AttentionSourcesRequest.approvals_after",
            "AttentionSourcesRequest.host_events_after",
            "AttentionSourcesRequest.questions_after",
        ],
        types: &["U64"],
    },
    // attention-receipt-outbox
    Group {
        class: Class::Pending(
            "the positions of one session's receipt outbox in the worker's journal, which the daemon's attention link carries: the journal takes the next position for every transition of every receipt of the session, so a position counts transitions that tell of no result as well (a record's `cursor`, a page's `head`, `through` and `recorded`, the store's `receipts_after`, which the worker keeps as the position the store has passed, and the bounds `from` and `to` of a run it cannot give), and a record's occurrence is the position of the action's `accepted` event in the journal's one order of events, which is the position the outbox row of that event has in a journal of the current schema. The daemon asks with `receipts_after` at nought and reads nothing of a page's receipt slice, so no device is shown one of these numbers by a path read here; whether a caller whose history has a bound is shown one once the store reads the slice, whether a position is copied into an event cursor or the end of an attention gap as a question record's sequence is, and which domain it takes, is not read",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AttentionReceiptRange.from",
            "AttentionReceiptRange.to",
            "AttentionReceiptRecord.cursor",
            "AttentionReceiptRecord.occurrence",
            "AttentionReceiptSlice.head",
            "AttentionReceiptSlice.recorded",
            "AttentionReceiptSlice.through",
            "AttentionSourcesRequest.receipts_after",
        ],
        types: &["U64"],
    },
    // gateway-connection
    Group {
        class: Class::Pending(
            "the identifier of one connection into the worker-owned gateway: whether it is allocated in increasing order (a count of the connections before the device's own) and a history-filtered method carries it to a device (the method table lists one that does)",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["DownstreamRequestId.connection"],
        types: &["GatewayConnectionId"],
    },
    // shell-counters
    Group {
        class: Class::Pending(
            "the root shell's prompt, working-directory, reader and edit-buffer counters count what the shell did before a device attached: whether a device is ever shown one, and which domain it takes, is the worker numbering work's first step",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "CommandBackend.prompt_generation",
            "EditorFence.prompt_generation",
            "EditorFence.reader_revision",
            "EditorState.buffer_revision",
            "FenceAcknowledgement.cwd_revision",
            "FenceAcknowledgement.prompt_generation",
            "FenceAcknowledgement.reader_revision",
            "LaunchEditor.buffer_revision",
            "LaunchEditor.cwd_revision",
            "LaunchEditor.prompt_generation",
            "RootCommandAcceptedParams.prompt_generation",
            "RootCommandBlockParams.cwd_revision",
            "RootCommandBlockParams.prompt_generation",
            "RootCommandBlockResult.prompt_generation",
            "RootCommandResolveParams.cwd_revision",
            "RootCommandResolveParams.prompt_generation",
            "RootEditorEnterParams.cwd_revision",
            "RootEditorEnterParams.prompt_generation",
            "RootEditorEnterParams.reader_revision",
            "RootEditorFenceParams.prompt_generation",
            "RootEditorFenceParams.reader_revision",
            "RootEditorLeaveParams.prompt_generation",
            "RootEditorLeaveParams.reader_revision",
            "RootEofDetachParams.prompt_generation",
            "ShellLaunchParams.expected_buffer_revision",
            "ShellLaunchParams.expected_prompt_generation",
            "ShellLaunchResult.buffer_revision",
            "ShellLaunchResult.prompt_generation",
        ],
        types: &[
            "CwdRevision",
            "EditorBufferRevision",
            "PromptGeneration",
            "ReaderRevision",
        ],
    },
    // input-sequence
    Group {
        class: Class::Pending(
            "an input stream's sequence: the worker's input lease sets the next sequence to nought when the lease is taken, released or given up by a detach, and accepts a write only at that number from the holder at that epoch, so it counts the accepted writes of one holder in one lease; whether a reader that is not the holder may see every write it counts, and which domain it takes, is not read",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "InputAck.accepted_through",
            "InputAck.sequence",
            "InputAck.through",
            "InputFrame.sequence",
            "InputLeaseState.next_sequence",
            "InputPastePathParams.next_sequence",
            "InputWriteParams.sequence",
            "InputWriteResult.sequence",
        ],
        types: &["InputSequence"],
    },
    // worker-unread
    Group {
        class: Class::Pending(
            "a worker sequence, source generation or window revision whose use by a device is not yet read (instance-list sequences, window revisions): the worker numbering work re-finds its use and gives it a row",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentInstanceEvent.sequence",
            "AgentInstanceList.sequence",
            "AttachmentViewportResult.window_revision",
            "DecoderLedgerEntry.source_generation",
            "PendingResource.source_generation",
            "PluginAdmissionsAck.report_seq",
            "ProjectionReset.window_revision",
            "ProjectionSnapshot.window_revision",
        ],
        types: &["SourceGeneration", "U64"],
    },
    // terminal-rows
    Group {
        class: Class::Pending(
            "a terminal row identifier or a position in the viewport (terminal row numbers are not yet read): whether a device that attached later is shown a row number that counts the rows before it, and which domain it takes",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "HyperlinkRange.row",
            "ProjectedRow.row",
            "ProjectedViewport.screen_top_row",
            "ProjectedViewport.top_row",
            "ProjectionDelta.oldest_retained_row",
            "ProjectionRowPage.oldest_retained_row",
            "ProjectionSnapshot.oldest_retained_row",
            "ViewportPosition.above",
            "ViewportPosition.line",
            "ViewportPosition.row",
        ],
        types: &["U64"],
    },
    // draft-revisions
    Group {
        class: Class::Pending(
            "a draft's revision, which a device echoes to bind an update or an attachment: it counts every change the draft takes, among them the attachment binding that the worker's claim and its outcome both do, so a counted change exists that the owner is not shown (draft_of in the transfer service refuses another principal's call in the same words as for a draft that was never made, and the case another_principals_draft_and_a_gone_draft_are_refused_alike_and_the_draft_stands holds that refusal and that it leaves the draft's revision as it was, not that the revision counts only changes its reader is shown); whether it can be kept as it is, and where the copy that goes to the plugin broker leads, is not read",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &[
            "AgentDraftAddAttachmentParams.expected_revision",
            "DraftDiscardParams.expected_revision",
            "DraftFacts.revision",
            "DraftReadResult.revision",
            "DraftRecord.revision",
            "DraftUpdateParams.expected_revision",
            "InputPastePathParams.binding_occurrence",
            "InputPastePathParams.shown_revision",
            "InputPastePathResult.draft_revision",
            "InputPasteReadResult.revision",
            "PasteAction.binding_occurrence",
            "PasteAction.shown_revision",
            "PasteBegin.binding_occurrence",
            "PasteBegin.shown_revision",
            "PasteFile.binding_occurrence",
            "PasteProof.draft_revision",
            "PasteReport.binding_occurrence",
            "PasteReport.shown_revision",
            "PasteReported.draft_revision",
        ],
        types: &["DraftRevision"],
    },
    // receipt-revision
    Group {
        class: Class::Pending(
            "a receipt's revision: it starts at one when the receipt is first written and rises by one at each update of that receipt, so it counts the receipt's own updates and not the host's receipts; the worker's journal writes it for the receipts of the worker's actions and the plugin catalogue writes it for the receipts that action.read answers for a catalogue action; whether every reader of a receipt is shown each update it counts is not read",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["Receipt.revision"],
        types: &["U64"],
    },
    // frame-admission-revision
    Group {
        class: Class::Pending(
            "whether the admission revision a local frame carries is the host authority revision",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["FrameId.revision", "FrameId.round"],
        types: &["U64"],
    },
    // notification-sequence
    Group {
        class: Class::Pending(
            "a notification event's position in its stream: whether the stream counts from the host's start or from the subscriber's",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["Notification.sequence"],
        types: &["EventSequence"],
    },
    // attention-gap
    Group {
        class: Class::Pending(
            "class not decided: an offset or a token, decided with the output numbers and with the automation journal's numbers per grant. The numbers are the bounds of a range that a source can no longer read, and a gap of the automation journal is shown to any device with the automation right and a full history, while its bounds are positions of the one order that every grant's events share, so they count journal events that came outside that device's grants. The gaps of a session's records and of the semantic sources are correct as kept today (a caller whose history reaches every moment may read every position they count); they wait here only because a class belongs to a row, not to a source",
        ),
        owner: Some(Owner::WorkerNumbering),
        fields: &["AttentionGap.from_sequence", "AttentionGap.to_sequence"],
        types: &["U64"],
    },
    // action-observation
    Group {
        class: Class::Kept {
            reason: "the subject revision and the source position of a late observation that the worker writes to its journal: no protocol type holds the record, the journal's list of observations has no reader outside tests, and the binding revision the record copies keeps its own row",
            readers: "the worker's journal only; no method and no notification carries the record",
            unread_holders: &["ActionObservation"],
        },
        owner: None,
        fields: &[
            "ActionObservation.source_cursor",
            "ActionObservation.subject_revision",
        ],
        types: &["U64"],
    },
    // description-facts-link
    Group {
        class: Class::Kept {
            reason: "counters of the worker's description facts, between the worker and the daemon: the daemon reads the revision once and asks for the facts after it, the frames that hold them travel only on the daemon's descriptions connection, which the worker checks and refuses without naming a number, and the event cursor drives duplicate drop and order and reaches a device only inside a description's provenance, under that row's rule",
            readers: "the daemon's description link; no device reads these rows from the host",
            unread_holders: &[
                "DescriptionEvent",
                "DescriptionFacts",
                "DescriptionFactsRequest",
            ],
        },
        owner: None,
        fields: &[
            "DescriptionEvent.cursor",
            "DescriptionFacts.revision",
            "DescriptionFactsRequest.after",
        ],
        types: &["U64"],
    },
    // description-provenance
    Group {
        class: Class::Kept {
            reason: "the context revision and the first and last event cursor of one session's description: the daemon's description service counts the revision for that session from 0 in its context tracker, and the worker supplies the cursors with the session's events, so neither counts anything outside the session; they reach a caller only when its history reaches the whole session, and generated text only through the session's own description or the voice description, which dates generated text at the session's creation; the controller's history_reaches_the_session carries the guard for the whole session, and the case generated_text_reaches_only_a_caller_whose_history_covers_the_whole_session holds that guard's boundary and the access to generated text, not every provenance field and not the voice description",
            readers: "session.describe for a caller whose history reaches the session, and the voice description, admitted on the session's creation date",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "DescriptionProvenance.context_revision",
            "DescriptionProvenance.source_cursor_from",
            "DescriptionProvenance.source_cursor_to",
        ],
        types: &["U64"],
    },
    // profile-revision
    Group {
        class: Class::Kept {
            reason: "the revision of a signed description profile, chosen by the profile's author: it counts the author's releases and no activity of the host, so no session date reaches it",
            readers: "the provenance of a description, and the change summary's model text (the profile's id and revision), which a caller of visit.changed with a history bound may be shown",
            unread_holders: &[],
        },
        owner: None,
        fields: &["DescriptionProvenance.profile_revision"],
        types: &["U64"],
    },
    // question-revisions
    Group {
        class: Class::Kept {
            reason: "a question's revision: it is written once when the question is created and once more when it is answered, cancelled or expired, so it is 1 or 2 and the question's state shows which; it counts only that question's own changes and the reader is shown every one",
            readers: "question.read, question.answer and question.cancel, the question preview, and the text of the refusal that names the revision",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AnswerRecord.question_revision",
            "NamedQuestionPreview.revision",
            "Question.revision",
            "QuestionAnswerParams.expected_revision",
            "QuestionCancelParams.expected_revision",
            "QuestionResolveResult.revision",
        ],
        types: &["QuestionRevision"],
    },
    // display-number
    Group {
        class: Class::Kept {
            reason: "a session's alias, allocated in increasing order per environment and used even when the creation fails, so it counts the sessions the environment created: a reader can learn from the gaps how many sessions the environment allocated, and that is the named limit of this row",
            readers: "every reader of a session summary, a share offer or a held share: grant.held, the command line, voice and exports; an archive import fences an endpoint by it",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "HeldShare.display_number",
            "SessionSummary.display_number",
            "ShareOffer.display_number",
        ],
        types: &["DisplayNumber"],
    },
    // display-number-local
    Group {
        class: Class::Kept {
            reason: "the same number as the session's display number, written by the daemon into the descriptor and the launch spec of that session's worker: it adds nothing beyond the limit of the display number, even where the launch spec reaches a text such as the worker's endpoint name",
            readers: "the daemon and the one worker of that session: the launch frame, the worker's own check and the endpoint's name",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "WorkerDescriptor.display_number",
            "WorkerLaunchSpec.display_number",
        ],
        types: &["DisplayNumber"],
    },
    // local-access-sequence
    Group {
        class: Class::Kept {
            reason: "a local-access statement's position within the generation that sent it, written by the daemon and kept by the worker as the highest it has applied: the frames that hold it are accepted only on the daemon's authority connection, and the refusal texts name no number",
            readers: "the daemon and the worker over the authority connection; no device",
            unread_holders: &["LocalAccess", "LocalAccessAck"],
        },
        owner: None,
        fields: &["LocalAccess.sequence", "LocalAccessAck.sequence"],
        types: &["U64"],
    },
    // device-codes
    Group {
        class: Class::Kept {
            reason: "a colour component, a palette index or a key code that the terminal standard or the console defines, or the repeat count of one key record that the device itself sent: none counts what the host did",
            readers: "paired devices and local callers through the terminal output and the input methods",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "CellColour.indexed",
            "ConsoleKey.control_keys",
            "ConsoleKey.repeat",
            "ConsoleKey.scan_code",
            "ConsoleKey.unicode",
            "ConsoleKey.virtual_key",
            "PaletteOverride.index",
            "Rgb.blue",
            "Rgb.green",
            "Rgb.red",
        ],
        types: &["integer"],
    },
    // limits-and-budgets
    Group {
        class: Class::Kept {
            reason: "a limit, a budget, a span or a size that the owner or the service configures, that the host compiles or that a caller asks for, or the part of a call's span that is left to its deadline: it bounds what may happen and counts nothing that did",
            readers: "local callers and paired devices through the configuration, enrolment, description and voice methods",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "ConfigurationCeilings.session_limit",
            "ConfiguredEnrolmentBudgets.cached_payload_bytes",
            "ConfiguredEnrolmentBudgets.compilation_ms",
            "ConfiguredEnrolmentBudgets.expanded_pack_bytes",
            "ConfiguredEnrolmentBudgets.metadata_bytes",
            "ConfiguredEnrolmentBudgets.metadata_entries",
            "ConfiguredEnrolmentBudgets.object_count",
            "ConfiguredEnrolmentBudgets.package_bytes",
            "ConfiguredEnrolmentBudgets.retained_generations",
            "ConfiguredEnrolmentBudgets.retained_metadata_bytes",
            "ConfiguredEnrolmentBudgets.transfer_bytes",
            "ConfiguredLimits.attachments_per_host",
            "ConfiguredLimits.control_frame_bytes",
            "ConfiguredLimits.input_frame_bytes",
            "ConfiguredLimits.outstanding_mutations",
            "ConfiguredLimits.send_queue_bytes",
            "DescriptionBudgets.process_memory_bytes",
            "DescriptionBudgets.reserve_bytes",
            "VoiceContextSelection.text_tokens",
            "VoiceControlAnswer.heartbeat.remaining_seconds",
            "VoiceControlResult.heartbeat.remaining_seconds",
            "VoiceManagedTerms.context_bytes",
            "VoiceManagedTerms.heartbeat_seconds",
            "VoiceManagedTerms.maximum_session_seconds",
            "VoiceManagedTerms.minimum_request_seconds",
            "VoicePrepareResult.token_cap",
            "VoiceRate.minimum_seconds",
            "VoiceSessionControl.broker.heartbeat_seconds",
            "VoiceSessionControl.host.heartbeat_seconds",
            "VoiceStartParams.duration_seconds",
        ],
        types: &["integer"],
    },
    // message-parts
    Group {
        class: Class::Kept {
            reason: "the index of one frame among the frames of one message, or how many there are, numbered from one by the sender of that message: it is the same for every reader and counts no event",
            readers: "the peers of the plugin admissions exchange",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "AdmissionsHeader.parts",
            "PluginAdmissions.part",
            "PluginAdmissions.parts",
            "PluginAdmissionsAck.part",
            "PluginAdmissionsAck.parts",
        ],
        types: &["integer"],
    },
    // own-launch-number
    Group {
        class: Class::Kept {
            reason: "the client's own number for a launch, which the host and the worker echo and never allocate: a reader is shown back what it sent",
            readers: "the client that sent it, through the input lane",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "InputAck.launch",
            "InputBarrier.launch",
            "LaneLaunch.launch",
        ],
        types: &["integer"],
    },
    // host-selection-counts
    Group {
        class: Class::Kept {
            reason: "a count the host makes for one answer from the context it selected for it, or of how far one send of that selection has come (the appends it holds, the provider acknowledged and no acknowledgement came for): it counts that selection and no history before a reader's bound",
            readers: "local callers and paired devices through the voice methods",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "VoiceContextSelection.secrets_stripped",
            "VoiceContextSendResult.queued.appends",
            "VoiceNewsItem.context.appended",
            "VoiceNewsItem.context.of",
            "VoiceNewsItem.context.unconfirmed",
            "VoicePrepareResult.message_count",
        ],
        types: &["integer"],
    },
    // omitted-paths
    Group {
        class: Class::Kept {
            reason: "how many of one version's changed paths its list left out: a count of paths in one stored record, not of events in a history",
            readers: "local callers and paired devices through the change-set reads",
            unread_holders: &[],
        },
        owner: None,
        fields: &["ChangeSetVersionRecord.omitted_changes"],
        types: &["U64"],
    },
    // authority-counts
    Group {
        class: Class::Kept {
            reason: "how many retained revocation records still await acknowledgement from every enrolled host, whatever their age: it has no date and no relation to any history",
            readers: "the host's own checks of the authority feed; whether a method result carries it is not read here",
            unread_holders: &[],
        },
        owner: None,
        fields: &["AuthorityFeedStatus.unacknowledged_records"],
        types: &["integer"],
    },
    Group {
        class: Class::Kept {
            reason: "how many names of one revision's fence evidence the daemon already has, which the notice carries as the start of the next page: a position in a list between the daemon and a worker, not an event of a history",
            readers: "the daemon and the worker; whether a device reads the notice is not read here",
            unread_holders: &[],
        },
        owner: None,
        fields: &["AuthorityRevisionNotice.evidence_from"],
        types: &["integer"],
    },
    Group {
        class: Class::Kept {
            reason: "how many failed confirmations an invitation still allows: it counts attempts against one invitation before any pairing, not events of a history, and no history bound applies before enrolment",
            readers: "the owner through the pairing views, and the candidate that was refused",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "PairOwnerView.remaining_confirmations",
            "PairStatus.open.remaining_confirmations",
            "RendezvousMessage.refused.remaining_confirmations",
        ],
        types: &["integer"],
    },
    Group {
        class: Class::Kept {
            reason: "how many times one condition occurred since it was first seen, counting the occurrences that de-duplication suppressed: an item whose condition was first seen before a reader's bound is not shown to that reader, so the count of an item it is shown never includes an occurrence before its history",
            readers: "local callers and paired devices through the attention reads",
            unread_holders: &[],
        },
        owner: None,
        fields: &["AttentionItem.occurrences"],
        types: &["U64"],
    },
    Group {
        class: Class::Pending(
            "how many items the host dropped to stay inside its own bound: the read filters the items and the gaps a viewer sees but not this count, so a device with a history bound is shown the host's count, which includes items from before its history and items of sessions it does not see; the omission work narrows it to what the reader's history reaches",
        ),
        owner: Some(Owner::OmissionCounts),
        fields: &["AttentionReadResult.dropped"],
        types: &["U64"],
    },
    Group {
        class: Class::Kept {
            reason: "the frames of an input window: a device's own window counts client frames at a fixed limit that the host states, and the window the worker gives a lane and the credit it gives back count queue entries of one lease epoch, two for each frame, at most the lane's fixed window: none counts typing before a reader's attach",
            readers: "the controller and the worker on the lane, and a paired device for its own fixed window",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "InputLaneReady.frames",
            "InputWindow.frames",
            "LaneCredit.frames",
            "LaneWindow.frames",
        ],
        types: &["integer"],
    },
    Group {
        class: Class::Kept {
            reason: "the position of one item in the news of one voice call on the host's own key, and the last position a device says it received: the call numbers its own news from one in the order it records an item, drops the items a heartbeat acknowledged and, past the most it keeps, the oldest one, which the next answer says with `dropped`, and a newer progress item of a context send takes the place of that send's older one, so a gap that `dropped` does not tell is that send's own earlier progress, which the newer item states, so the number counts only that call's own items, each a happening of the call (a delegation its side channel heard, a write the provider refused, how far a context send has come, the call's end); a heartbeat is answered only to the device that started the call, and another device is refused",
            readers: "the device that started the call, through voice.control",
            unread_holders: &[],
        },
        owner: None,
        fields: &["VoiceControlArm.heartbeat.after_seq", "VoiceNews.seq"],
        types: &["U64"],
    },
    Group {
        class: Class::Kept {
            reason: "where in one call a delegation was heard, in milliseconds from the call's start, as the provider's own event states it: the host copies the number from that event into the news item and into the `heard` answer for the device that started the call, and `voice.delegate` takes the same number back and refuses one above the call's elapsed time plus a tolerance of 20,000 ms (one heartbeat interval, since the offset is the provider's clock and the comparison is the host's), so it is a point on that call's own timeline and not a position in a sequence the host recorded",
            readers: "the device that started the call, through voice.control and the news of its heartbeats",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "VoiceControlAnswer.heard.offset_ms",
            "VoiceControlResult.heard.offset_ms",
            "VoiceNewsItem.delegation.offset_ms",
        ],
        types: &["U64"],
    },
    Group {
        class: Class::Kept {
            reason: "how many rows of the host's own-key call file one forgetting deleted: the file holds one row for each call the host placed on the owner's own key until the host confirms that the call closed, and no key, no session description and nothing a person said, so the count is of the host's own calls and no session dates it; a reader learns from it how many such calls the host still held, and that is the named limit of this row",
            readers: "a caller that holds host.manage, through voice.credential.forget_calls and the command line's `kr voice credential forget-calls`",
            unread_holders: &[],
        },
        owner: None,
        fields: &["VoiceCredentialForgetCallsResult.calls_forgotten"],
        types: &["integer"],
    },
    Group {
        class: Class::Kept {
            reason: "the flags byte and the signature counter that a security key reports in its authenticator data: the key writes both and signs them with the transcript, and the device passes them on inside an owner confirmation proof or a presence signer's enrolment assertion, so the counter is the key's own signature count, no session date reaches it, and the flags are a bit set (bit 0 user presence, bit 2 user verification) that counts nothing; the host only checks them (the flags are held to presence alone or with verification, the counter is bound into the signed bytes and never ordered) and a refusal of either is answered without the number; every holder of the proof and the assertion in the schema is a request or a parameter type, so no answer carries them back",
            readers: "the host, in the verification of a proof and of an enrolment, and the security key that wrote them",
            unread_holders: &[],
        },
        owner: None,
        fields: &[
            "SecurityKeyAuthenticator.counter",
            "SecurityKeyAuthenticator.flags",
        ],
        types: &["integer"],
    },
];

/// Returns the group that holds `field`, when one does.
#[must_use]
pub fn group_of(field: &str) -> Option<&'static Group> {
    TABLE.iter().find(|group| group.fields.contains(&field))
}

/// Returns the name of every schema definition that is a counter.
#[must_use]
pub fn counter_types(schema: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    if let Some(Value::Object(definitions)) = schema.get("$defs") {
        for (name, definition) in definitions {
            if definition.get("pattern").and_then(Value::as_str) == Some(COUNTER_PATTERN) {
                found.insert(name.clone());
            }
        }
    }
    found
}

/// The rule that keeps a field of the schema: its member name, its name as `Type.member` and the
/// types it holds.
type Keep = fn(&str, &str, &BTreeSet<String>) -> bool;

/// Whether a field is numbered: by a type that numbers, or by being a `U64` that is named for a
/// count.
fn is_numbered(member: &str, field: &str, types: &BTreeSet<String>) -> bool {
    let by_type = types.iter().any(|name| {
        NUMBERED_TYPES.contains(&name.as_str())
            || COMPOSITES.contains(&name.as_str())
            || name == PLAIN_INTEGER
    });
    let lower = member.to_ascii_lowercase();
    let by_name = types.contains(WIDE_COUNTER)
        && (PLAIN_NAME_PARTS.iter().any(|part| lower.contains(part))
            || NAMED_PLAIN_FIELDS.contains(&field));
    by_type || by_name
}

/// Returns every numbered field of the schema as `Type.member`, with the numbered types it holds.
///
/// A field is found through a reference, an optional value, a list or a map, and a reference to a
/// definition whose type is an integer is a plain integer, however many definitions it passes
/// through. The members of a nested object come after the member that holds it, and the variants
/// of an enum are the enum's own.
#[must_use]
pub fn numbered_fields(schema: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut found = BTreeMap::new();
    if let Some(Value::Object(definitions)) = schema.get("$defs") {
        for (name, definition) in definitions {
            collect(
                definition,
                name,
                &mut Vec::new(),
                definitions,
                is_numbered,
                &mut found,
            );
        }
    }
    found
}

/// Returns every field of the schema that holds the wider counter type, `U64`, as `Type.member`.
///
/// The type is the schema's type of sizes, limits, durations and counts alike, so a field of it is
/// numbered only when a person says so: it is a row, or it is in [`UNCLASSED_U64_FIELDS`].
#[must_use]
pub fn u64_fields(schema: &Value) -> BTreeSet<String> {
    let mut found = BTreeMap::new();
    if let Some(Value::Object(definitions)) = schema.get("$defs") {
        for (name, definition) in definitions {
            collect(
                definition,
                name,
                &mut Vec::new(),
                definitions,
                |_, _, types| types.contains(WIDE_COUNTER),
                &mut found,
            );
        }
    }
    found.into_keys().collect()
}

fn types_of(
    schema: &Value,
    definitions: &Map<String, Value>,
    through: &mut Vec<String>,
    found: &mut BTreeSet<String>,
) {
    let Value::Object(map) = schema else {
        return;
    };
    if let Some(reference) = map.get("$ref").and_then(Value::as_str)
        && let Some(name) = reference.rsplit('/').next()
    {
        found.insert(name.to_owned());
        if !through.iter().any(|seen| seen == name)
            && let Some(definition) = definitions.get(name)
        {
            through.push(name.to_owned());
            let mut behind = BTreeSet::new();
            types_of(definition, definitions, through, &mut behind);
            through.pop();
            if behind.contains(PLAIN_INTEGER) {
                found.insert(PLAIN_INTEGER.to_owned());
            }
        }
    }
    if map.get("pattern").and_then(Value::as_str) == Some(COUNTER_PATTERN) {
        found.insert(WIDE_COUNTER.to_owned());
    }
    let plain_integer = match map.get("type") {
        Some(Value::String(name)) => name == PLAIN_INTEGER,
        Some(Value::Array(names)) => names.iter().any(|name| name == PLAIN_INTEGER),
        _ => false,
    };
    if plain_integer {
        found.insert(PLAIN_INTEGER.to_owned());
    }
    for key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
        if let Some(Value::Array(items)) = map.get(key) {
            for item in items {
                types_of(item, definitions, through, found);
            }
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(item) = map.get(key) {
            types_of(item, definitions, through, found);
        }
    }
}

fn collect(
    node: &Value,
    owner: &str,
    path: &mut Vec<String>,
    definitions: &Map<String, Value>,
    keep: Keep,
    found: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match node {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get("properties") {
                for (member, schema) in properties {
                    let mut types = BTreeSet::new();
                    types_of(schema, definitions, &mut Vec::new(), &mut types);
                    let mut field = owner.to_owned();
                    for step in path.iter() {
                        field.push('.');
                        field.push_str(step);
                    }
                    field.push('.');
                    field.push_str(member);
                    if keep(member, &field, &types) {
                        found.entry(field).or_default().extend(types);
                    }
                }
            }
            for (key, value) in map {
                match key.as_str() {
                    "properties" => {
                        if let Value::Object(properties) = value {
                            for (member, schema) in properties {
                                path.push(member.clone());
                                collect(schema, owner, path, definitions, keep, found);
                                path.pop();
                            }
                        }
                    }
                    "$defs" => {}
                    _ => collect(value, owner, path, definitions, keep, found),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, owner, path, definitions, keep, found);
            }
        }
        _ => {}
    }
}

/// The definitions each root of the schema reaches: the root's own and every one that a definition
/// it reaches refers to, to the end of the references. What a root's message holds is in this set.
pub fn roots_reach(schema: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let none = Map::new();
    let definitions = schema
        .get("$defs")
        .and_then(Value::as_object)
        .unwrap_or(&none);
    let roots = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&none);
    roots
        .iter()
        .map(|(root, node)| {
            let mut reached = BTreeSet::new();
            let mut pending = references(node);
            while let Some(name) = pending.pop_first() {
                if !reached.insert(name.clone()) {
                    continue;
                }
                if let Some(definition) = definitions.get(&name) {
                    pending.extend(references(definition));
                }
            }
            (root.clone(), reached)
        })
        .collect()
}

/// The names of the definitions a node refers to directly, at any depth inside the node.
fn references(node: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if let Some(name) = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|target| target.strip_prefix("#/$defs/"))
                {
                    found.insert(name.to_owned());
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;
    use crate::schema::protocol_schema;

    /// What is missing from a site's class or owner, if anything. A number that gets a tool, or
    /// whose class is not known, names the work that builds it; a number that is kept names its
    /// reason and its readers and has no owner.
    fn site_problem(site: &Site) -> Option<&'static str> {
        match (site.class, site.owner) {
            (Class::Kept { .. }, Some(_)) => Some("a kept number has no owner"),
            (
                Class::Kept {
                    reason, readers, ..
                },
                None,
            ) if reason.is_empty() || readers.is_empty() => {
                Some("a kept number names its reason and its readers")
            }
            (Class::Kept { .. }, None) => None,
            (_, None) => Some("a number that gets a tool names the work that builds it"),
            (Class::Pending(""), Some(_)) => {
                Some("a number whose class is not known says what is not known")
            }
            (_, Some(_)) => None,
        }
    }

    fn rows() -> Vec<(&'static str, &'static Group)> {
        TABLE
            .iter()
            .flat_map(|group| group.fields.iter().map(move |field| (*field, group)))
            .collect()
    }

    /// KR-REQ-10.49: every counter type of the schema is either a numbered type or set aside with
    /// a reason, so a new counter type is not left out of the inventory by not being named.
    #[test]
    fn every_counter_type_is_numbered_or_set_aside() {
        let listed: BTreeSet<String> = NUMBERED_TYPES
            .iter()
            .copied()
            .chain(NOT_COUNTERS.iter().map(|(name, _)| *name))
            .map(str::to_owned)
            .collect();
        let found = counter_types(&protocol_schema());
        let unlisted: Vec<_> = found.difference(&listed).collect();
        let stale: Vec<_> = listed.difference(&found).collect();
        assert!(
            unlisted.is_empty() && stale.is_empty(),
            "counter types in neither list: {unlisted:?}; listed and not in the schema: {stale:?}"
        );
    }

    /// KR-REQ-10.49: the table's fields are the schema's numbered fields, each in one row group:
    /// a new numbered field fails here until a person gives it a class, and a field that went
    /// leaves a row that fails here until it is removed.
    #[test]
    fn the_table_names_every_numbered_field_once() {
        let found = numbered_fields(&protocol_schema());
        let rows = rows();
        let named: BTreeSet<&str> = rows.iter().map(|(field, _)| *field).collect();
        let without_row: Vec<_> = found
            .keys()
            .filter(|field| !named.contains(field.as_str()))
            .collect();
        let without_field: Vec<_> = named
            .iter()
            .filter(|field| !found.contains_key(**field))
            .collect();
        assert!(
            without_row.is_empty(),
            "numbered fields without a row: {without_row:?}"
        );
        assert!(
            without_field.is_empty(),
            "rows without a numbered field: {without_field:?}"
        );
        assert_eq!(
            named.len(),
            rows.len(),
            "a field is in two rows or twice in one"
        );
        assert!(TABLE.iter().all(|group| !group.fields.is_empty()));
    }

    /// KR-REQ-10.49: every field of the wider counter type is a row or is in the one list of fields
    /// with no class yet: a new field of that type fails here until a person puts it in one of them,
    /// a name in the list that the schema no longer has fails, and so does a field that is both.
    #[test]
    fn every_field_of_the_wider_counter_type_is_a_row_or_in_the_list() {
        let found = u64_fields(&protocol_schema());
        let rows: BTreeSet<&str> = rows().into_iter().map(|(field, _)| field).collect();
        let listed: BTreeSet<&str> = UNCLASSED_U64_FIELDS.iter().copied().collect();
        assert_eq!(
            listed.len(),
            UNCLASSED_U64_FIELDS.len(),
            "a name is listed twice"
        );
        let in_neither: Vec<_> = found
            .iter()
            .filter(|field| !rows.contains(field.as_str()) && !listed.contains(field.as_str()))
            .collect();
        let stale: Vec<_> = listed
            .iter()
            .filter(|field| !found.contains(**field))
            .collect();
        let in_both: Vec<_> = listed.intersection(&rows).collect();
        assert!(
            in_neither.is_empty() && stale.is_empty() && in_both.is_empty(),
            "fields in neither: {} ({:?}); listed and not in the schema: {stale:?}; rows that are \
             still listed: {in_both:?}",
            in_neither.len(),
            in_neither.iter().take(5).collect::<Vec<_>>()
        );
    }

    /// KR-REQ-10.49: the types a row's field holds are the types its group lists, and the group
    /// lists no type that none of its fields holds: a variant that gives a member of a row another
    /// numbered type, under the same name, leaves that member in the class it was given for the
    /// old type until a person says what it is.
    #[test]
    fn every_row_holds_the_types_of_its_group() {
        let found = numbered_fields(&protocol_schema());
        for group in TABLE {
            let listed: BTreeSet<&str> = group.types.iter().copied().collect();
            assert_eq!(listed.len(), group.types.len(), "{:?}", group.fields);
            let mut held = BTreeSet::new();
            for field in group.fields {
                let Some(types) = found.get(*field) else {
                    continue;
                };
                let outside: Vec<_> = types
                    .iter()
                    .filter(|name| !listed.contains(name.as_str()))
                    .collect();
                assert!(
                    outside.is_empty(),
                    "{field} holds {outside:?}, which its group does not list: {:?}",
                    group.types
                );
                held.extend(types.iter().map(String::as_str));
            }
            assert_eq!(
                held, listed,
                "{:?}: a type listed that no field of the group holds",
                group.fields
            );
        }
    }

    /// Every row says what it is: a number that is kept gives its reason and its readers, a number
    /// that is not known yet says what is not known and which work finds out, and a number that
    /// gets a tool has the work that builds it.
    #[test]
    fn every_row_says_what_it_is() {
        for group in TABLE {
            match group.class {
                Class::Kept {
                    reason, readers, ..
                } => {
                    assert!(group.owner.is_none(), "a kept number has no owner");
                    assert!(
                        !reason.is_empty() && !readers.is_empty(),
                        "{:?}",
                        group.fields
                    );
                }
                Class::Pending(unknown) => {
                    assert!(group.owner.is_some(), "{:?} names no owner", group.fields);
                    assert!(!unknown.is_empty(), "{:?}", group.fields);
                }
                Class::Offset(_) | Class::Token(_) | Class::Log | Class::Version(_) => {
                    assert!(
                        group.owner.is_some(),
                        "{:?} names no owner that builds it",
                        group.fields
                    );
                }
            }
        }
    }

    /// KR-REQ-10.49: the rows whose class is not known are the rows the lists name, by owner: a
    /// row leaves a list only by an edit of it, a new numbered field cannot enter the table as a
    /// pending row, or as one under an owner that has no list, without this case failing, and the
    /// owners that may hold such a row are these two and no others.
    #[test]
    fn the_rows_whose_class_is_not_known_are_the_ones_named() {
        let owners: Vec<Owner> = PENDING_ROWS.iter().map(|(owner, _)| *owner).collect();
        assert_eq!(
            owners,
            [Owner::WorkerNumbering, Owner::OmissionCounts],
            "the owners that may hold a row whose class is not known"
        );
        for (owner, pinned) in PENDING_ROWS {
            let in_table: BTreeSet<&str> = TABLE
                .iter()
                .filter(|group| {
                    matches!(group.class, Class::Pending(_)) && group.owner == Some(*owner)
                })
                .flat_map(|group| group.fields.iter().copied())
                .collect();
            let named: BTreeSet<&str> = pinned.iter().copied().collect();
            assert_eq!(named.len(), pinned.len(), "{owner:?}: a row is named twice");
            assert_eq!(in_table, named, "{owner:?}");
        }
        for group in TABLE {
            if matches!(group.class, Class::Pending(_)) {
                assert!(
                    matches!(group.owner, Some(owner) if owners.contains(&owner)),
                    "{:?}: a pending row has an owner that no list names",
                    group.fields
                );
            }
        }
    }

    /// KR-REQ-10.49: a root reaches the definitions its message refers to however many references
    /// lie between them: the worker's launch spec holds the admission header, which holds the frame
    /// id, so a number of the frame id is reached from the launch spec's root.
    #[test]
    fn references_are_followed_to_the_end() {
        let schema = protocol_schema();
        let reach = roots_reach(&schema);
        let roots = schema["properties"].as_object().expect("the roots");
        assert_eq!(
            reach.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            roots.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            "every root of the schema is taken, and no other name"
        );
        let launch = &reach["worker_launch_spec"];
        for definition in ["WorkerLaunchSpec", "AdmissionsHeader", "FrameId"] {
            assert!(launch.contains(definition), "{definition}");
        }
        assert!(
            !launch.contains("ActionObservation"),
            "a root does not reach what it does not refer to"
        );
    }

    /// The reaches of the roots outside [`ALLOWED_ROOTS`] that hold one of the types.
    fn roots_outside_the_allowed_ones(
        reach: &BTreeMap<String, BTreeSet<String>>,
        holders: &[&str],
    ) -> Vec<String> {
        let allowed: BTreeSet<&str> = ALLOWED_ROOTS.iter().map(|(root, _)| *root).collect();
        reach
            .iter()
            .filter(|(root, _)| !allowed.contains(root.as_str()))
            .flat_map(|(root, definitions)| {
                holders
                    .iter()
                    .filter(|holder| definitions.contains(**holder))
                    .map(move |holder| format!("{root} reaches {holder}"))
            })
            .collect()
    }

    /// KR-REQ-10.49: the types that a group names as held by no device's reading are reached by no
    /// root of the schema outside the allowed roots, however many references lie between, every row
    /// of such a group is held by one of its listed types, and the allowed list holds only roots
    /// that reach such a type, each with its reason.
    #[test]
    fn a_number_no_device_reads_is_reached_by_no_root_outside_the_allowed_ones() {
        let reach = roots_reach(&protocol_schema());
        let mut unread = BTreeSet::new();
        for group in TABLE {
            let Class::Kept { unread_holders, .. } = group.class else {
                continue;
            };
            if !unread_holders.is_empty() {
                for field in group.fields {
                    let holder = field.split('.').next().unwrap_or_default();
                    assert!(
                        unread_holders.contains(&holder),
                        "{field} is a row of a group that names its unread holders, and {holder} is not one of them"
                    );
                }
            }
            for holder in unread_holders {
                assert!(
                    group
                        .fields
                        .iter()
                        .any(|field| field.split('.').next() == Some(*holder)),
                    "{holder} holds no row of its group"
                );
                assert!(
                    reach
                        .values()
                        .any(|definitions| definitions.contains(*holder)),
                    "{holder} is not in the schema"
                );
                unread.insert(*holder);
            }
        }
        let holders: Vec<&str> = unread.into_iter().collect();
        assert!(!holders.is_empty(), "no group names a type no device reads");
        assert_eq!(
            roots_outside_the_allowed_ones(&reach, &holders),
            Vec::<String>::new()
        );
        for (root, reason) in ALLOWED_ROOTS {
            assert!(
                reach.contains_key(*root),
                "{root} is not a root of the schema"
            );
            assert!(!reason.is_empty(), "{root} gives no reason");
            assert!(
                holders.iter().any(|holder| reach[*root].contains(*holder)),
                "{root} is allowed and reaches no such type"
            );
        }
        for holder in ["WorkerDescriptor", "WorkerLaunchSpec", "FrameId"] {
            assert!(
                !roots_outside_the_allowed_ones(&reach, &[holder]).is_empty(),
                "{holder} is reached by a root that a device may read, so it cannot be named as held by no device's reading"
            );
        }
    }

    /// KR-REQ-10.49: every change-set version field, and every field that holds a version
    /// reference, carries one of the version forms, and nothing else carries one.
    #[test]
    fn every_change_set_version_field_carries_its_form() {
        let found = numbered_fields(&protocol_schema());
        let versioned: BTreeSet<&str> = found
            .iter()
            .filter(|(_, types)| types.contains("ChangeSetVersion") || types.contains("VersionRef"))
            .map(|(field, _)| field.as_str())
            .collect();
        let with_form: BTreeSet<&str> = rows()
            .into_iter()
            .filter(|(_, group)| matches!(group.class, Class::Version(_)))
            .map(|(field, _)| field)
            .collect();
        // A review's versions are `U64` fields named for a version, and carry the form of a
        // review. They are named here and not read from the table, so that a row that leaves the
        // form leaves one side of the comparison and not both.
        let reviews: BTreeSet<&str> = [
            "ReviewState.acknowledged_version",
            "ReviewState.current_version",
        ]
        .into();
        let review_rows: BTreeSet<&str> = rows()
            .into_iter()
            .filter(|(_, group)| matches!(group.class, Class::Version(VersionForm::Review)))
            .map(|(field, _)| field)
            .collect();
        assert_eq!(
            review_rows, reviews,
            "the rows of the review form are the two named here"
        );
        for field in &reviews {
            assert_eq!(
                found.get(*field),
                Some(&BTreeSet::from([WIDE_COUNTER.to_owned()])),
                "{field} is a `U64` named for a version"
            );
        }
        let expected: BTreeSet<&str> = versioned
            .iter()
            .copied()
            .chain(reviews.iter().copied())
            .chain(["ReviewAcknowledgeParams.version"])
            .collect();
        assert_eq!(with_form, expected);
        assert!(!versioned.is_empty());
    }

    /// KR-REQ-10.49: every site of the binding and capability revisions is in the inventory
    /// as an equality token, and so are the daemon's places that keep and compare the device's own
    /// numbers for a draft; a site the host's code no longer holds fails here.
    #[test]
    fn every_binding_and_capability_revision_site_is_a_token() {
        let found = numbered_fields(&protocol_schema());
        for (field, types) in &found {
            let class = group_of(field).map(|group| group.class);
            if types.contains("AgentBindingRevision") {
                assert_eq!(class, Some(Class::Token(Domain::Binding)), "{field}");
            }
            if types.contains("CapabilityRevision")
                && field.as_str() != "PluginCapabilityEvidence.revision"
            {
                assert_eq!(class, Some(Class::Token(Domain::Capability)), "{field}");
            }
        }
        for field in [
            "AgentBindingState.binding_revision",
            "AgentSnapshotEntry.binding_revision",
            "AgentMutationTarget.binding_revision",
            "AgentMutationResult.binding_revision",
            "AgentResourceEvent.binding_revision",
            "QuestionSource.agent_binding_revision",
            "ActionTarget.agent_binding_revision",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Token(Domain::Binding)),
                "{field}"
            );
        }
        assert!(
            matches!(
                group_of("PluginCapabilityEvidence.revision").map(|group| group.class),
                Some(Class::Kept { .. })
            ),
            "an installation's evidence revision is environment state"
        );
        assert!(
            SITES
                .iter()
                .any(|site| site.file.starts_with("crates/kr-transfer/")),
            "the daemon's draft store is a site"
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for site in SITES {
            let text = std::fs::read_to_string(root.join(site.file))
                .unwrap_or_else(|error| panic!("{}: {error}", site.file));
            assert!(
                text.contains(site.needle),
                "{} no longer holds {:?}",
                site.file,
                site.needle
            );
            assert_eq!(site_problem(site), None, "{}", site.file);
            if let Class::Token(domain) = site.class {
                assert_eq!(domain, Domain::Binding, "{}", site.file);
            }
        }
    }

    /// KR-REQ-10.49: a site says what its class needs, as a row does: a number that gets a tool
    /// names the work that builds it, and a number that is kept names its reason and has no owner.
    #[test]
    fn every_site_names_what_its_class_needs() {
        for site in SITES {
            assert_eq!(site_problem(site), None, "{}", site.file);
        }
        let site = |class, owner| Site {
            file: "crates/kr-protocol/src/numbering/inventory.rs",
            needle: "pub struct Site",
            class,
            owner,
            note: "a case's own site",
        };
        let kept = |reason, readers| Class::Kept {
            reason,
            readers,
            unread_holders: &[],
        };
        assert_eq!(
            site_problem(&site(kept("a reason", "a reader"), None)),
            None,
            "a kept site names its reason and has no owner"
        );
        assert!(
            site_problem(&site(
                kept("a reason", "a reader"),
                Some(Owner::ItemRevisions)
            ))
            .is_some(),
            "a kept site has no owner"
        );
        assert!(
            site_problem(&site(kept("", "a reader"), None)).is_some(),
            "a kept site names its reason"
        );
        assert!(
            site_problem(&site(kept("a reason", ""), None)).is_some(),
            "a kept site names its readers"
        );
        assert_eq!(
            site_problem(&site(
                Class::Token(Domain::Binding),
                Some(Owner::WorkerNumbering)
            )),
            None,
            "a token site names its domain and the work that builds it"
        );
        assert!(
            site_problem(&site(Class::Token(Domain::Binding), None)).is_some(),
            "a token site names the work that builds it"
        );
    }

    /// KR-REQ-10.49: only the pending confirmation carries the catalogue numbers to the owner.
    #[test]
    fn plugin_setup_keeps_both_catalogue_numbers_in_the_pending_confirmation() {
        let reach = roots_reach(&protocol_schema());
        let roots: Vec<_> = reach
            .iter()
            .filter(|(_, definitions)| definitions.contains("PluginSetupPlan"))
            .map(|(root, _)| root.as_str())
            .collect();
        assert_eq!(roots, ["owner_confirmation_pending_result"]);
        for field in [
            "PluginSetupPlan.admission_revision",
            "PluginSetupPlan.generation",
        ] {
            let group = group_of(field).expect("a catalogue number has a row");
            assert_eq!(group.types, ["U64"], "{field}");
            assert!(
                matches!(
                    group.class,
                    Class::Kept {
                        unread_holders: [],
                        ..
                    }
                ),
                "{field}"
            );
        }
    }

    /// KR-REQ-10.49: the agent snapshot's `from_node` and the nodes it counts over are in the node
    /// domain, and the broker's `snapshot_id` is an equality token of the snapshot domain: the
    /// field names carry no counter type, so the lists of plain fields have to find them.
    #[test]
    fn the_node_and_snapshot_rows_are_present() {
        for field in [
            "AgentSnapshotParams.from_node",
            "SemanticContinuation.from_node",
            "AgentSnapshotEntry.node",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Offset(Domain::Node)),
                "{field}"
            );
        }
        for field in [
            "AgentResourceSnapshot.snapshot_id",
            "AgentResourceSnapshotContinuation.snapshot_id",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Token(Domain::Snapshot)),
                "{field}"
            );
        }
    }

    /// KR-REQ-10.49: the broker's resource snapshot `cursor`, the stream's `sequence` and
    /// its `parent_sequence` are three members of one domain, so a view that installs the snapshot
    /// and applies the events above its cursor sees one offset in all three.
    #[test]
    fn the_resource_snapshot_and_its_stream_share_one_domain() {
        for field in [
            "AgentResourceSnapshot.cursor",
            "AgentResourceEvent.sequence",
            "AgentResourceEvent.parent_sequence",
        ] {
            assert_eq!(
                group_of(field).map(|group| group.class),
                Some(Class::Offset(Domain::ResourceSequence)),
                "{field}"
            );
        }
    }

    /// KR-REQ-10.49: a field the schema declares with the plain integer type is numbered, whatever
    /// its name: the reader finds `revision` and `version` fields of that type that have no counter
    /// type, and fields of that type that are not named like a counter at all.
    #[test]
    fn a_field_the_schema_declares_as_a_plain_integer_is_numbered() {
        let found = numbered_fields(&protocol_schema());
        for field in [
            "ConfigurationDocument.revision",
            "ConfigurationDocument.version",
            "ProtocolVersion.major",
            "PairStatus.open.remaining_confirmations",
            "VoiceStartParams.duration_seconds",
            "MethodEntry.version",
            "MutationRequest.method_version",
            "Receipt.method_version",
            "Request.method_version",
        ] {
            assert!(
                found
                    .get(field)
                    .is_some_and(|types| types.contains(PLAIN_INTEGER)),
                "{field} is not found as a plain integer"
            );
        }
    }

    /// Whether a schema node declares the integer type.
    fn declares_integer(node: &Value) -> bool {
        match node.get("type") {
            Some(Value::String(name)) => name == "integer",
            Some(Value::Array(names)) => names.iter().any(|name| name == "integer"),
            _ => false,
        }
    }

    /// The names of the definitions that are an integer: the ones that declare the type, and the ones
    /// that are only a reference to one of those, by name and not by following the reader's way.
    fn integer_definitions(schema: &Value) -> BTreeSet<String> {
        let Some(Value::Object(definitions)) = schema.get("$defs") else {
            return BTreeSet::new();
        };
        let mut names: BTreeSet<String> = definitions
            .iter()
            .filter(|(_, definition)| declares_integer(definition))
            .map(|(name, _)| name.clone())
            .collect();
        loop {
            let before = names.len();
            for (name, definition) in definitions {
                let only_a_reference = definition.as_object().is_some_and(|map| map.len() == 1);
                let target = definition
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|reference| reference.rsplit('/').next());
                if only_a_reference && target.is_some_and(|target| names.contains(target)) {
                    names.insert(name.clone());
                }
            }
            if names.len() == before {
                return names;
            }
        }
    }

    /// Counts the places where a field's schema declares the integer type, by walking the schema
    /// and not by the reader: a node of that type that sits below a `properties` entry, and a
    /// reference below one to a definition that is an integer.
    fn integer_nodes_below_properties(
        node: &Value,
        below: bool,
        integers: &BTreeSet<String>,
    ) -> usize {
        let Value::Object(map) = node else {
            return match node {
                Value::Array(items) => items
                    .iter()
                    .map(|item| integer_nodes_below_properties(item, below, integers))
                    .sum(),
                _ => 0,
            };
        };
        let own = usize::from(
            below
                && (declares_integer(node)
                    || map
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|reference| reference.rsplit('/').next())
                        .is_some_and(|name| integers.contains(name))),
        );
        own + map
            .iter()
            .map(|(key, value)| match key.as_str() {
                "$defs" => value.as_object().map_or(0, |definitions| {
                    definitions
                        .values()
                        .map(|definition| {
                            integer_nodes_below_properties(definition, false, integers)
                        })
                        .sum()
                }),
                "properties" => value.as_object().map_or(0, |properties| {
                    properties
                        .values()
                        .map(|property| integer_nodes_below_properties(property, true, integers))
                        .sum()
                }),
                _ => integer_nodes_below_properties(value, below, integers),
            })
            .sum::<usize>()
    }

    /// KR-REQ-10.49: a reference to a definition whose type is an integer is found, in each place a
    /// field's type can stand: a property, a property that may be null, a reference through
    /// another definition, a variant's member, a map's value and a tuple's item. A place the reader
    /// misses fails here, and so does one the independent count misses and the reader finds.
    #[test]
    fn a_reference_to_an_integer_definition_is_found_wherever_it_stands() {
        let version = || serde_json::json!({ "$ref": "#/$defs/Version" });
        let schema = serde_json::json!({
            "$defs": {
                "Version": { "type": "integer", "minimum": 0 },
                "Alias": { "$ref": "#/$defs/Version" },
                "Name": { "type": "string" },
                "Sample": {
                    "properties": {
                        "plain": version(),
                        "maybe": { "anyOf": [version(), { "type": "null" }] },
                        "aliased": { "$ref": "#/$defs/Alias" },
                        "map": { "type": "object", "additionalProperties": version() },
                        "pair": { "type": "array", "prefixItems": [version()] },
                        "text": { "$ref": "#/$defs/Name" }
                    }
                },
                "Choice": {
                    "oneOf": [{
                        "type": "object",
                        "properties": { "kind": { "const": "a" }, "count": version() }
                    }]
                }
            }
        });
        let found = numbered_fields(&schema);
        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "Choice.count",
                "Sample.aliased",
                "Sample.map",
                "Sample.maybe",
                "Sample.pair",
                "Sample.plain"
            ]
        );
        assert!(found.values().all(|types| types.contains(PLAIN_INTEGER)));
        assert_eq!(
            integer_nodes_below_properties(&schema, false, &integer_definitions(&schema)),
            found.len(),
            "the independent count finds as many places as the reader finds fields"
        );
    }

    /// A field that may be absent is declared with the integer type and null together: the reader
    /// finds it as a plain integer, and a field of another type that may be null is not found.
    #[test]
    fn a_field_that_may_be_null_is_found_as_a_plain_integer() {
        let schema = serde_json::json!({
            "$defs": {
                "Sample": {
                    "properties": {
                        "maybe": { "type": ["integer", "null"] },
                        "text": { "type": ["string", "null"] },
                        "plain": { "type": "integer" }
                    }
                }
            }
        });
        let found = numbered_fields(&schema);
        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            ["Sample.maybe", "Sample.plain"]
        );
    }

    /// KR-REQ-10.49: the reader finds every field the schema declares with the plain integer type,
    /// counted another way: a new field of that type that the reader misses fails here.
    #[test]
    fn every_plain_integer_field_of_the_schema_is_found() {
        let schema = protocol_schema();
        let found = numbered_fields(&schema)
            .values()
            .filter(|types| types.contains(PLAIN_INTEGER))
            .count();
        assert_eq!(
            found,
            integer_nodes_below_properties(&schema, false, &integer_definitions(&schema))
        );
    }
}
