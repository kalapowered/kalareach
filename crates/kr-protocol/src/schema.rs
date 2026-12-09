//! Deterministic JSON Schema and method-table generation.
//!
//! Rust is canonical. The TypeScript package is generated from the schema this module produces, so
//! a change to a Rust type flows to the schema, and from the schema to TypeScript. Both steps have
//! a `--check` mode that fails when the committed output no longer matches, which is what keeps
//! the two languages from drifting.
//!
//! The output is byte stable: every object is a sorted map, the indentation is fixed and each file
//! ends with one newline.

use schemars::{JsonSchema, Schema, SchemaGenerator, generate::SchemaSettings, json_schema};
use serde_json::{Map, Value, json};

use crate::account::{MembershipLease, OrganisationPolicy, PolicyAuthority};
use crate::action::{
    ActionObservation, ExpirationTombstone, FenceEvidence, FencedAction, RetrustEvidence,
    RevocationBarrier, TimeAdapterReading, TimeCheckpoint,
};
use crate::actor::ActorEnvelope;
use crate::agent::{
    AgentApprovalInspectParams, AgentApprovalInspectResult, AgentApprovalRespondParams,
    AgentApprovalRespondResult, AgentBindingState, AgentCancelParams, AgentCapabilitiesParams,
    AgentCapabilitiesResult, AgentCommandsParams, AgentCommandsResult, AgentConversationParams,
    AgentConversationResult, AgentMutationResult, AgentPromptParams, AgentSnapshotParams,
    AgentSnapshotResult, AgentSteerParams, AgentTerminalCommandsParams,
    AgentTerminalCommandsResult, PluginActionInvokeParams, PluginActionInvokeResult,
};
use crate::agent_programs::{
    AgentAdmission, AgentProgram, HostAgentProgramsListParams, HostAgentProgramsListResult,
    HostSearchPathReportParams, HostSearchPathReportResult, ProgramLookup, SearchPathRecord,
    SearchPathSource,
};
use crate::archive::{
    ArchiveDescriptor, BackupGenerationPublication, BackupWriterRecord, RecoveryBundle,
    RecoveryKit, SignedArchiveManifest,
};
use crate::attachment::{
    AttachmentConfigureParams, AttachmentSummary, AttachmentViewportParams,
    AttachmentViewportResult, GeometryResult, GeometryState, SessionAttachParams,
    SessionAttachResult, SessionDetachParams, SessionDetachResult, TerminalGeometryTransferParams,
    TerminalResizeParams,
};
use crate::attention::{
    AttentionAcknowledgeParams, AttentionAcknowledgeResult, AttentionApprovalRecord,
    AttentionApprovalSlice, AttentionAutomationSubject, AttentionBarrier,
    AttentionBarrierAcknowledged, AttentionGap, AttentionHostRecord, AttentionHostSlice,
    AttentionItem, AttentionItemRevision, AttentionQuestionRecord, AttentionQuestionSlice,
    AttentionQuietHoursParams, AttentionQuietHoursResult, AttentionReadParams, AttentionReadResult,
    AttentionReceiptRange, AttentionReceiptRecord, AttentionReceiptSlice, AttentionRecordRef,
    AttentionRecordText, AttentionSourcePage, AttentionSourcesRequest, AttentionTextAnswer,
    AttentionTextRequest, ChangeSummary, LogViewState, QuietHours, RetainedLogView,
    ReviewAcknowledgeParams, ReviewAcknowledgeResult, ReviewReadParams, ReviewReadResult,
    ReviewState, ReviewSubject, SemanticChange, VisitAcknowledgeParams, VisitAcknowledgeResult,
    VisitChangedParams, VisitChangedResult,
};
use crate::authority::MethodEntry;
use crate::automation::{
    AttentionNoticeParams, CausalBudgetSummary, EdgeCondition, NodeOutput, NodeReceiptSummary,
    NodeStatus, RequestReviewParams, RunTestsParams, ShellCommandParams, WorkflowActionKind,
    WorkflowAlert, WorkflowAlertKind, WorkflowDeadlines, WorkflowDefinition,
    WorkflowDefinitionSummary, WorkflowEdge, WorkflowEnableParams, WorkflowEnableResult,
    WorkflowInstallParams, WorkflowInstallResult, WorkflowNode, WorkflowPauseParams,
    WorkflowPauseResult, WorkflowReadParams, WorkflowReadResult, WorkflowRearmParams,
    WorkflowRearmResult, WorkflowResourceScope, WorkflowRunParams, WorkflowRunResult,
    WorkflowRunStatus, WorkflowRunSummary, WorkflowTrigger,
};
use crate::backup_bundle::{BackupBundlePlace, BackupBundleWriteParams, BackupBundleWriteResult};
use crate::backup_checkpoint::{BackupCheckpointParams, BackupCheckpointResult, HostCheckpoint};
use crate::backup_read::{BackupBundle, BackupReadParams, BackupReadResult, BackupSignIn};
use crate::backup_setup::{
    BackupEnableCause, BackupEnableParams, BackupEnableResult, BackupHostKeys, BackupLastAttempt,
    BackupSetupState, BackupStatusParams, BackupStatusResult, BackupStorageState,
    BackupStorageUnread, BackupUnusable,
};
use crate::broker::{
    ActionToken, ActionTokenClaim, CapabilityMap, DecoderLedgerEntry, DecodingTrust,
    InstanceCapabilityRecord, LaunchProfile, PreparedEffect,
};
use crate::catalogue::{
    CatalogueAddParams, CatalogueAddResult, CatalogueBudgets, CatalogueDelegation,
    CatalogueListParams, CatalogueListResult, CataloguePinParams, CataloguePinResult,
    CatalogueRemoveParams, CatalogueRemoveResult, CatalogueSummary, CatalogueSyncParams,
    CatalogueSyncResult, PluginCapabilitiesParams, PluginCapabilitiesResult,
    PluginCapabilityEvidence, PluginCapabilityGrant, PluginEnableParams, PluginEnableResult,
    PluginGrantParams, PluginGrantResult, PluginInstallParams, PluginInstallResult,
    PluginListParams, PluginListResult, PluginPinParams, PluginPinResult, PluginRemoveParams,
    PluginRemoveResult, PluginSummary,
};
use crate::changeset::{
    CaptureCount, ChangeSetVersionRecord, ChangeSetVersionSummary, ChangesetCaptureParams,
    ChangesetCaptureResult, ChangesetMaterializeParams, ChangesetMaterializeResult,
    ChangesetReadParams, ChangesetReadResult, DiffApplyParams, DiffApplyResult, DiffEntry,
    DiffReadParams, DiffReadResult, EvidenceReference, MaterialisationRecord,
    MaterialisationResult, ObservedPath,
};
use crate::collection_keys::CollectionKeyRecord;
use crate::confirmation::{
    HostClockEstablishParams, HostClockEstablishResult, OwnerConfirmationCompleteParams,
    OwnerConfirmationCompleteResult, OwnerConfirmationPendingParams,
    OwnerConfirmationPendingResult, OwnerConfirmationRequestParams, OwnerConfirmationRequestResult,
    OwnerSignerEnrolParams, OwnerSignerEnrolResult, OwnerSignerListParams, OwnerSignerListResult,
    OwnerSignerRemoveParams, OwnerSignerRemoveResult,
};
use crate::delivery::{
    DeliveryDestinationConfigureParams, DeliveryDestinationConfigureResult,
    DeliveryDestinationKind, DeliveryDestinationListParams, DeliveryDestinationListResult,
    DeliveryDestinationRemoveParams, DeliveryDestinationRemoveResult,
    DeliveryDestinationSecretSetParams, DeliveryDestinationSecretSetResult,
    DeliveryDestinationSummary, DestinationSecret, DestinationSecretKind, ExternalDestinationKind,
    MailAccount, MailSecurity,
};
use crate::describe::{
    DescriptionCompletion, DescriptionConfigureParams, DescriptionDownload,
    DescriptionDownloadAction, DescriptionDownloadParams, DescriptionEvent, DescriptionEventKind,
    DescriptionFacts, DescriptionFactsPage, DescriptionFactsRequest, DescriptionProvenance,
    DescriptionRepository, DescriptionSetup, DescriptionSetupParams, SessionDescribeParams,
    SessionDescribeResult, SessionRenameParams, SessionRenameResult,
};
use crate::desktop::{
    CapabilityChecks, CapabilityChecksFailure, CapabilityChecksState, CapabilityRecord,
    DesktopCapabilityReport, DesktopChecksAnswer, DesktopChecksRequest, DesktopContext,
    EnvironmentCapabilitiesCheckParams, EnvironmentCapabilitiesParams,
    EnvironmentCapabilitiesResult, SleepInhibitionState,
};
use crate::envelope::{ControlFrame, MutationRequest, Notification, Request, Response};
use crate::error::ProtocolError;
use crate::frame::StreamHeader;
use crate::gateway::{DeclarativeTable, EvidenceGap, PendingResource, RichMethodTable};
use crate::glance::{SessionGlanceParams, SessionGlanceResult};
use crate::grant::Grant;
use crate::hello::{ActionWindow, ClientOffer, ConnectReply, HelloReply, HostSelection};
use crate::host_account::{
    AccountAttempt, AccountReport, AccountSignInParams, AccountSignInStarted, AccountSignOutParams,
    AccountSignedOut, AccountState, AccountStatusParams,
};
use crate::hostinfo::{
    EffectiveConfiguration, EnvironmentListResult, HostDoctorResult, HostInfoResult, SupportBundle,
    configuration::ConfigurationDocument,
};
use crate::identity::{
    BridgeFrame, BridgeHello, BridgeHelloAck, EnvironmentEnrolParams, EnvironmentEnrolResult,
    EnvironmentEnrolment, EnvironmentForgetParams, EnvironmentForgetResult,
    EnvironmentInventoryParams, EnvironmentInventoryResult, EnvironmentInventoryRow,
    EnvironmentRefreshParams, EnvironmentRefreshResult,
};
use crate::ids;
use crate::ids::SessionRef;
use crate::input::{
    InputAck, InputAcquireParams, InputAcquireResult, InputFrame, InputInterruptParams,
    InputLeaseResult, InputLeaseState, InputReleaseParams, InputWriteParams, InputWriteResult,
};
use crate::invitation::{
    PairCancelParams, PairConfirmParams, PairConfirmResult, PairInviteParams, PairInviteResult,
    PairingSecurityEvent, RendezvousMessage,
};
use crate::launch_commands::{
    NamedLaunch, ShellLaunchCommandsListParams, ShellLaunchCommandsListResult,
    ShellLaunchCommandsRemoveParams, ShellLaunchCommandsRemoveResult,
    ShellLaunchCommandsSaveParams, ShellLaunchCommandsSaveResult,
};
use crate::local::{
    ControllerConnectionRole, ForwardedMutation, ForwardedRequest, LocalHello, LocalHelloAck,
};
use crate::machine::{
    MachineChange, MachineExpected, MachineGroup, MachineJoinParams, MachineMergeParams,
    MachineSplitParams, MachineStepResult,
};
use crate::mailbox::{EnvelopePlaintext, SealedEnvelope};
use crate::method::REGISTRY;
use crate::network_proxy::{
    NetworkProxyLoginClearParams, NetworkProxyLoginResult, NetworkProxyLoginSetParams,
};
use crate::offer::{
    OfferAcknowledgeParams, OfferAcknowledgeResult, OfferBeginParams, OfferCloseAnswer,
    OfferCloseReason, OfferCloseRequest, OfferConfirmAnswer, OfferConfirmRequest,
    OfferSourceAnswer, OfferSourceRequest, OfferStanding,
};
use crate::organisation::{
    ExclusiveManagementEvent, HostPolicyConfirmParams, HostPolicyConfirmResult,
    MembershipPresentParams, MembershipPresentResult, OrganisationEnrolParams,
    OrganisationEnrolResult, OrganisationEnrolmentView, OrganisationExclusiveSetParams,
    OrganisationExclusiveSetResult, OrganisationLeaseView, OrganisationListParams,
    OrganisationListResult, OrganisationMemberView, OrganisationPolicyApplyParams,
    OrganisationPolicyApplyResult, OrganisationWithdrawParams,
};
use crate::pairing::{
    AuthorityRevisionRecord, DirectChallenge, DirectRedeemProof, GenerationCheckpoint,
    OwnerConfirmationProof, OwnerConfirmationRequest, PairFinishRequest, PairStatus, ProposedGrant,
    RevocationAcknowledgement, RevocationRequest, SignedClientBundle, SignedHostBundle,
};
use crate::paste::{
    InputPastePathParams, InputPastePathResult, InputPasteReadParams, InputPasteReadResult,
    PasteOutcome, PasteReason,
};
use crate::preauth::{
    PairFinishResult, PairRedeemParams, PairRedeemResult, PairStatusParams, PairStatusResult,
};
use crate::privacy::{
    PrivacyCompletion, PrivacyDisabled, PrivacyExported, PrivacyGenerationAck,
    PrivacyGenerationNotice, PrivacyKept, PrivacyOutstanding, PrivacyReport,
    PrivacyRetainedDeleteParams, PrivacyRetainedDeleteResult, PrivacySession,
    PrivacySessionStanding, PrivacySetParams, PrivacyStatusParams, PrivacyUnavailable,
};
use crate::project::{
    InclusionPreview, OperationRecord, PreviewEntry, ProjectAdoptParams, ProjectAdoptResult,
    ProjectCloneParams, ProjectCloneResult, ProjectInitParams, ProjectInitResult,
    ProjectListParams, ProjectListResult, ProjectLocationAttachParams, ProjectLocationAttachResult,
    ProjectLocationAuthoriseParams, ProjectLocationAuthoriseResult, ProjectLocationListParams,
    ProjectLocationListResult, ProjectLocationWithdrawParams, ProjectLocationWithdrawResult,
    ProjectOperationCancelParams, ProjectOperationCancelResult, ProjectReadParams,
    ProjectReadResult, ProjectSummary, WorkspaceCreateParams, WorkspaceCreateResult,
    WorkspaceListParams, WorkspaceListResult, WorkspaceReadParams, WorkspaceReadResult,
    WorkspaceRemoveParams, WorkspaceRemoveResult, WorkspaceSummary,
};
use crate::projection::{
    AgentInstanceEvent, AgentInstanceList, AgentInstanceSummary, AgentResourceCause,
    AgentResourceContentClass, AgentResourceEvent, AgentResourceSnapshot,
    AgentResourceSnapshotContinuation, ProjectionDelta, ProjectionReset, ProjectionRowPage,
    ProjectionSnapshot,
};
use crate::push::{
    DevicePushRegisterParams, DevicePushRegisterResult, PushDeliveryAck, PushDeliveryCredential,
    PushDeliveryRequest, PushInstallationBinding, PushRegistrationAnswer,
    PushRegistrationChallenge, PushRequest, PushSenderRecord, PushSenderRenewal,
    PushSenderRevocation,
};
use crate::question::{
    Alert, AlertCreateParams, AlertCreateResult, AnswerRecord, ItemCreateParams, ItemCreateResult,
    ItemForm, ItemInput, Question, QuestionAnswer, QuestionAnswerParams, QuestionCancelOwnParams,
    QuestionCancelParams, QuestionChoice, QuestionCreateParams, QuestionCreateResult,
    QuestionEvent, QuestionOwnResult, QuestionReadOwnParams, QuestionReadParams,
    QuestionReadResult, QuestionResolveResult, QuestionSource, QuietItem,
};
use crate::receipt::{
    ActionCancelParams, ActionCancelResult, ActionReadParams, ActionReadResult, Receipt,
    ReceiptResponse,
};
use crate::recovery::{
    AgentInstancesParams, AgentInstancesResult, EventsSnapshotParams, EventsSnapshotResult,
    EventsSubscribeParams, EventsSubscribeResult, HistoryPageParams, HistoryPageResult,
    HistoryTimesParams, HistoryTimesResult, OutputEvent, OutputTime, ResyncRequired,
};
use crate::relay::{
    RelayConsumptionAck, RelayConsumptionReport, RelayLeaseAck, RelayLeaseRequest,
    SignedRelayConsumptionReceipt, SignedRelayInstanceRegistration,
};
use crate::root::{
    EditorBusyEvent, EditorFence, FencePublication, LaunchSurfaceChanged,
    RootCommandAcceptedParams, RootCommandAcceptedResult, RootCommandBlockParams,
    RootCommandBlockResult, RootCommandResolveParams, RootCommandResolveResult,
    RootEditorEnterParams, RootEditorEnterResult, RootEditorFenceParams, RootEditorFenceResult,
    RootEditorLeaveParams, RootEditorLeaveResult, RootEofDetachParams, RootEofDetachResult,
    ShellLaunchParams, ShellLaunchResult, ShellLaunchSurfaceParams, ShellLaunchSurfaceResult,
};
use crate::semantic::SemanticContinuation;
use crate::service::ServiceRequestSignature;
use crate::session::{
    ClosureRecord, SessionCloseParams, SessionCloseResult, SessionCreateParams,
    SessionCreateResult, SessionListParams, SessionListResult, SessionOpenParams,
    SessionOpenResult, SessionReadParams, SessionReadResult, SessionSummary,
};
use crate::session_command_result::{
    CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
};
use crate::session_external::{SessionExternalStartParams, SessionExternalStartResult};
use crate::session_processes::{
    ProcessBoot, ProcessListing, ProcessRole, ProcessStanding, SessionProcess,
    SessionProcessesParams, SessionProcessesResult,
};
use crate::sharing::{
    AuthorityFeedStatus, DeviceKeysCompleteParams, DeviceKeysCompleteResult, DeviceKeysDeclaration,
    DeviceListParams, DeviceListResult, DevicePreviewKeyUpdateParams, DevicePreviewKeyUpdateResult,
    DeviceRevokeParams, DeviceSummary, GrantCreateParams, GrantCreateResult, GrantHeldParams,
    GrantHeldResult, GrantListParams, GrantListResult, GrantRedeemParams, GrantRedeemResult,
    GrantRevokeParams, GrantSummary, GrantTransferParams, GrantTransferResult, HeldShare,
    InvitationPreview, LiveScreenPreview, NamedApprovalPreview, NamedQuestionPreview, OfferKey,
    OfflineValidityPolicy, RevocationResult, RoleSelection, SessionScreenPreviewParams,
    SessionScreenPreviewResult, ShareKey, ShareOffer,
};
use crate::signal::{
    AgentSignalChange, AgentSignalNotice, AgentSignalOutcome, AgentSignalSetParams,
    AgentSignalSetResult, AgentSignalState, SignalAgent,
};
use crate::skill::{
    AgentToolsInstallResult, AgentToolsInstallUserParams, AgentToolsInstallUserResult,
    AgentToolsParams, AgentToolsRemoveResult, AgentToolsStatusResult, ChangeManifest,
    ChangeOperation, InstalledFile,
};
use crate::sync::{SealedRecoveryBundle, SyncConflictCopy, SyncObjectRecord};
use crate::test_report::{TestReport, TestReportsParams, TestReportsResult};
use crate::transfer::{
    AgentDraftAddAttachmentParams, AgentDraftAddAttachmentResult, AttachmentContribution,
    AttachmentHandle, AttachmentReadGrant, DownloadBeginParams, DownloadBeginResult,
    DownloadChunkParams, DownloadChunkResult, DownloadPlacement, DraftCreateParams,
    DraftCreateResult, DraftDiscardParams, DraftDiscardResult, DraftReadParams, DraftReadResult,
    DraftRecord, DraftUpdateParams, DraftUpdateResult, SessionImagesCursor, SessionImagesParams,
    SessionImagesResult, TransferStreamsParams, TransferStreamsResult, UploadBeginParams,
    UploadBeginResult, UploadCancelParams, UploadCancelResult, UploadChunkParams,
    UploadChunkResult, UploadFinishParams, UploadFinishResult, UploadStatusParams,
    UploadStatusResult,
};
use crate::update::{
    HostStopParams, HostStopResult, HostUpdateHandoverParams, HostUpdateHandoverResult,
};
use crate::voice::{
    VoiceActionPlan, VoiceConfirmationProof, VoiceConfirmationRequest, VoiceContextParams,
    VoiceContextResult, VoiceContextSelection, VoiceDelegateParams, VoiceDelegateResult,
    VoiceGrantParams, VoiceGrantResult, VoiceGrantStatement, VoiceInstructions, VoiceManagedTerms,
    VoicePrepareParams, VoicePrepareProvider, VoicePrepareResult, VoiceRate, VoiceSessionControl,
    VoiceSessionDescriptor, VoiceStartParams, VoiceStartResult, VoiceStopParams, VoiceStopResult,
};
use crate::voice_credential::{
    VoiceCredentialForgetCallsParams, VoiceCredentialForgetCallsResult, VoiceCredentialKind,
    VoiceCredentialRemoveParams, VoiceCredentialRemoveResult, VoiceCredentialSetParams,
    VoiceCredentialSetResult, VoiceLateStart,
};
use crate::voice_host::{
    VoiceContextSendParams, VoiceContextSendResult, VoiceContextState, VoiceContextStop,
    VoiceControlAnswer, VoiceControlArm, VoiceControlParams, VoiceControlResult, VoiceEndReason,
    VoiceHostCallState, VoiceHostRefusal, VoiceNews, VoiceNewsItem, VoiceNote, VoiceProviderClose,
};
use crate::worker::{
    AuthorityRevisionAck, AuthorityRevisionNotice, ControllerGenerationToken, GenerationAccepted,
    GenerationChallenge, WorkerDescriptor, WorkerLaunchSpec, WorkerReady, WorkerRendezvous,
    WorkerVerifyChallenge, WorkerVerifyProof,
};

/// The generated JSON Schema bundle.
pub const SCHEMA_FILE_NAME: &str = "kalareach-protocol.schema.json";

/// The generated method and authority table.
pub const METHOD_AUTHORITY_FILE_NAME: &str = "method-authority.json";

/// Adds one root type to the bundle.
macro_rules! roots {
    ($generator:ident, $properties:ident, $($name:literal => $type:ty),+ $(,)?) => {
        $(
            let schema = $generator.subschema_for::<$type>();
            $properties.insert($name.to_owned(), schema.to_value());
        )+
    };
}

/// Builds the JSON Schema bundle for every root protocol message.
///
/// The bundle is one document: a root object whose properties name the root messages and whose
/// `$defs` hold every referenced type exactly once. One document means the generated TypeScript is
/// one module with no duplicated interfaces.
#[must_use]
pub fn protocol_schema() -> Value {
    let mut generator: SchemaGenerator = SchemaSettings::draft2020_12().into_generator();
    let mut properties = Map::new();
    roots! {
        generator, properties,
        "action_cancel_params" => ActionCancelParams,
        "action_observation" => ActionObservation,
        "action_cancel_result" => ActionCancelResult,
        "action_read_params" => ActionReadParams,
        "action_read_result" => ActionReadResult,
        "action_window" => ActionWindow,
        "action_token" => ActionToken,
        "action_token_claim" => ActionTokenClaim,
        "actor_envelope" => ActorEnvelope,
        "agent_approval_inspect_params" => AgentApprovalInspectParams,
        "agent_approval_inspect_result" => AgentApprovalInspectResult,
        "agent_approval_respond_params" => AgentApprovalRespondParams,
        "agent_approval_respond_result" => AgentApprovalRespondResult,
        "agent_binding_state" => AgentBindingState,
        "agent_cancel_params" => AgentCancelParams,
        "agent_capabilities_params" => AgentCapabilitiesParams,
        "agent_capabilities_result" => AgentCapabilitiesResult,
        "agent_commands_params" => AgentCommandsParams,
        "agent_commands_result" => AgentCommandsResult,
        "agent_conversation_params" => AgentConversationParams,
        "agent_conversation_result" => AgentConversationResult,
        "agent_instance_event" => AgentInstanceEvent,
        "agent_instances_params" => AgentInstancesParams,
        "agent_instances_result" => AgentInstancesResult,
        "agent_instance_list" => AgentInstanceList,
        "agent_instance_summary" => AgentInstanceSummary,
        "agent_mutation_result" => AgentMutationResult,
        "agent_prompt_params" => AgentPromptParams,
        "agent_resource_cause" => AgentResourceCause,
        "agent_resource_content_class" => AgentResourceContentClass,
        "agent_resource_event" => AgentResourceEvent,
        "agent_resource_snapshot" => AgentResourceSnapshot,
        "agent_resource_snapshot_continuation" => AgentResourceSnapshotContinuation,
        "agent_snapshot_params" => AgentSnapshotParams,
        "agent_snapshot_result" => AgentSnapshotResult,
        "agent_steer_params" => AgentSteerParams,
        "agent_terminal_commands_params" => AgentTerminalCommandsParams,
        "agent_terminal_commands_result" => AgentTerminalCommandsResult,
        "archive_descriptor" => ArchiveDescriptor,
        "backup_generation_publication" => BackupGenerationPublication,
        "backup_writer_record" => BackupWriterRecord,
        "collection_key_record" => CollectionKeyRecord,
        "attachment_configure_params" => AttachmentConfigureParams,
        "attachment_summary" => AttachmentSummary,
        "attachment_viewport_params" => AttachmentViewportParams,
        "attachment_viewport_result" => AttachmentViewportResult,
        "attention_acknowledge_params" => AttentionAcknowledgeParams,
        "attention_acknowledge_result" => AttentionAcknowledgeResult,
        "attention_automation_subject" => AttentionAutomationSubject,
        "attention_barrier" => AttentionBarrier,
        "attention_barrier_acknowledged" => AttentionBarrierAcknowledged,
        "attention_gap" => AttentionGap,
        "attention_approval_record" => AttentionApprovalRecord,
        "attention_approval_slice" => AttentionApprovalSlice,
        "attention_host_record" => AttentionHostRecord,
        "attention_host_slice" => AttentionHostSlice,
        "attention_item" => AttentionItem,
        "attention_item_revision" => AttentionItemRevision,
        "attention_question_record" => AttentionQuestionRecord,
        "attention_question_slice" => AttentionQuestionSlice,
        "attention_quiet_hours_params" => AttentionQuietHoursParams,
        "attention_quiet_hours_result" => AttentionQuietHoursResult,
        "attention_read_params" => AttentionReadParams,
        "attention_read_result" => AttentionReadResult,
        "attention_receipt_range" => AttentionReceiptRange,
        "attention_receipt_record" => AttentionReceiptRecord,
        "attention_receipt_slice" => AttentionReceiptSlice,
        "attention_record_ref" => AttentionRecordRef,
        "attention_record_text" => AttentionRecordText,
        "attention_source_page" => AttentionSourcePage,
        "attention_sources_request" => AttentionSourcesRequest,
        "attention_text_answer" => AttentionTextAnswer,
        "attention_text_request" => AttentionTextRequest,
        "change_summary" => ChangeSummary,
        "log_view_state" => LogViewState,
        "quiet_hours" => QuietHours,
        "retained_log_view" => RetainedLogView,
        "review_acknowledge_params" => ReviewAcknowledgeParams,
        "review_acknowledge_result" => ReviewAcknowledgeResult,
        "review_read_params" => ReviewReadParams,
        "review_read_result" => ReviewReadResult,
        "review_state" => ReviewState,
        "review_subject" => ReviewSubject,
        "semantic_change" => SemanticChange,
        "visit_acknowledge_params" => VisitAcknowledgeParams,
        "visit_acknowledge_result" => VisitAcknowledgeResult,
        "visit_changed_params" => VisitChangedParams,
        "visit_changed_result" => VisitChangedResult,
        "authority_revision_ack" => AuthorityRevisionAck,
        "authority_revision_notice" => AuthorityRevisionNotice,
        "authority_revision_record" => AuthorityRevisionRecord,
        "capability_map" => CapabilityMap,
        "capability_checks" => CapabilityChecks,
        "capability_checks_failure" => CapabilityChecksFailure,
        "capability_checks_state" => CapabilityChecksState,
        "capability_record" => CapabilityRecord,
        "catalogue_add_params" => CatalogueAddParams,
        "catalogue_add_result" => CatalogueAddResult,
        "catalogue_budgets" => CatalogueBudgets,
        "catalogue_delegation" => CatalogueDelegation,
        "catalogue_list_params" => CatalogueListParams,
        "catalogue_list_result" => CatalogueListResult,
        "catalogue_pin_params" => CataloguePinParams,
        "catalogue_pin_result" => CataloguePinResult,
        "catalogue_remove_params" => CatalogueRemoveParams,
        "catalogue_remove_result" => CatalogueRemoveResult,
        "catalogue_summary" => CatalogueSummary,
        "catalogue_sync_params" => CatalogueSyncParams,
        "catalogue_sync_result" => CatalogueSyncResult,
        "client_offer" => ClientOffer,
        "closure_record" => ClosureRecord,
        "connect_reply" => ConnectReply,
        "control_frame" => ControlFrame,
        "controller_connection_role" => ControllerConnectionRole,
        "controller_generation_token" => ControllerGenerationToken,
        "declarative_table" => DeclarativeTable,
        "decoder_ledger_entry" => DecoderLedgerEntry,
        "decoding_trust" => DecodingTrust,
        "desktop_capability_report" => DesktopCapabilityReport,
        "desktop_checks_answer" => DesktopChecksAnswer,
        "desktop_checks_request" => DesktopChecksRequest,
        "desktop_context" => DesktopContext,
        "direct_challenge" => DirectChallenge,
        "direct_redeem_proof" => DirectRedeemProof,
        "envelope_plaintext" => EnvelopePlaintext,
        "environment_capabilities_check_params" => EnvironmentCapabilitiesCheckParams,
        "environment_capabilities_params" => EnvironmentCapabilitiesParams,
        "environment_capabilities_result" => EnvironmentCapabilitiesResult,
        "environment_enrol_params" => EnvironmentEnrolParams,
        "environment_enrol_result" => EnvironmentEnrolResult,
        "environment_enrolment" => EnvironmentEnrolment,
        "environment_forget_params" => EnvironmentForgetParams,
        "environment_forget_result" => EnvironmentForgetResult,
        "environment_inventory_params" => EnvironmentInventoryParams,
        "environment_inventory_result" => EnvironmentInventoryResult,
        "environment_inventory_row" => EnvironmentInventoryRow,
        "environment_refresh_params" => EnvironmentRefreshParams,
        "environment_refresh_result" => EnvironmentRefreshResult,
        "bridge_frame" => BridgeFrame,
        "bridge_hello" => BridgeHello,
        "bridge_hello_ack" => BridgeHelloAck,
        "evidence_gap" => EvidenceGap,
        "expiration_tombstone" => ExpirationTombstone,
        "fence_evidence" => FenceEvidence,
        "fenced_action" => FencedAction,
        "configuration_document" => ConfigurationDocument,
        "effective_configuration" => EffectiveConfiguration,
        "support_bundle" => SupportBundle,
        "environment_list_result" => EnvironmentListResult,
        "events_snapshot_params" => EventsSnapshotParams,
        "events_snapshot_result" => EventsSnapshotResult,
        "events_subscribe_params" => EventsSubscribeParams,
        "events_subscribe_result" => EventsSubscribeResult,
        "forwarded_mutation" => ForwardedMutation,
        "forwarded_request" => ForwardedRequest,
        "generation_accepted" => GenerationAccepted,
        "generation_challenge" => GenerationChallenge,
        "generation_checkpoint" => GenerationCheckpoint,
        "geometry_result" => GeometryResult,
        "geometry_state" => GeometryState,
        "authority_feed_status" => AuthorityFeedStatus,
        "device_list_params" => DeviceListParams,
        "device_list_result" => DeviceListResult,
        "device_keys_complete_params" => DeviceKeysCompleteParams,
        "device_keys_complete_result" => DeviceKeysCompleteResult,
        "device_keys_declaration" => DeviceKeysDeclaration,
        "device_preview_key_update_params" => DevicePreviewKeyUpdateParams,
        "device_preview_key_update_result" => DevicePreviewKeyUpdateResult,
        "device_push_register_params" => DevicePushRegisterParams,
        "device_push_register_result" => DevicePushRegisterResult,
        "device_revoke_params" => DeviceRevokeParams,
        "device_summary" => DeviceSummary,
        "grant" => Grant,
        "grant_create_params" => GrantCreateParams,
        "grant_create_result" => GrantCreateResult,
        "grant_held_params" => GrantHeldParams,
        "grant_held_result" => GrantHeldResult,
        "grant_list_params" => GrantListParams,
        "grant_list_result" => GrantListResult,
        "grant_redeem_params" => GrantRedeemParams,
        "grant_redeem_result" => GrantRedeemResult,
        "grant_revoke_params" => GrantRevokeParams,
        "grant_transfer_params" => GrantTransferParams,
        "grant_transfer_result" => GrantTransferResult,
        "grant_summary" => GrantSummary,
        "held_share" => HeldShare,
        "invitation_preview" => InvitationPreview,
        "live_screen_preview" => LiveScreenPreview,
        "named_approval_preview" => NamedApprovalPreview,
        "named_launch" => NamedLaunch,
        "named_question_preview" => NamedQuestionPreview,
        "offer_key" => OfferKey,
        "offline_validity_policy" => OfflineValidityPolicy,
        "revocation_result" => RevocationResult,
        "role_selection" => RoleSelection,
        "share_key" => ShareKey,
        "share_offer" => ShareOffer,
        "hello_reply" => HelloReply,
        "history_page_params" => HistoryPageParams,
        "history_page_result" => HistoryPageResult,
        "history_times_params" => HistoryTimesParams,
        "history_times_result" => HistoryTimesResult,
        "output_time" => OutputTime,
        "host_doctor_result" => HostDoctorResult,
        "host_info_result" => HostInfoResult,
        "host_selection" => HostSelection,
        "host_stop_params" => HostStopParams,
        "host_stop_result" => HostStopResult,
        "host_update_handover_params" => HostUpdateHandoverParams,
        "host_update_handover_result" => HostUpdateHandoverResult,
        "input_acquire_params" => InputAcquireParams,
        "input_acquire_result" => InputAcquireResult,
        "input_ack" => InputAck,
        "input_frame" => InputFrame,
        "input_interrupt_params" => InputInterruptParams,
        "input_lease_result" => InputLeaseResult,
        "input_lease_state" => InputLeaseState,
        "input_release_params" => InputReleaseParams,
        "input_write_params" => InputWriteParams,
        "input_write_result" => InputWriteResult,
        "instance_capability_record" => InstanceCapabilityRecord,
        "launch_profile" => LaunchProfile,
        "local_hello" => LocalHello,
        "local_hello_ack" => LocalHelloAck,
        "machine_change" => MachineChange,
        "machine_expected" => MachineExpected,
        "machine_group" => MachineGroup,
        "machine_join_params" => MachineJoinParams,
        "machine_merge_params" => MachineMergeParams,
        "machine_split_params" => MachineSplitParams,
        "machine_step_result" => MachineStepResult,
        "membership_lease" => MembershipLease,
        "method_entry" => MethodEntry,
        "mutation_request" => MutationRequest,
        "notification" => Notification,
        "organisation_policy" => OrganisationPolicy,
        "output_event" => OutputEvent,
        "policy_authority" => PolicyAuthority,
        "owner_confirmation_proof" => OwnerConfirmationProof,
        "owner_confirmation_request" => OwnerConfirmationRequest,
        "pair_finish_request" => PairFinishRequest,
        "pair_redeem_params" => PairRedeemParams,
        "pair_redeem_result" => PairRedeemResult,
        "pair_status" => PairStatus,
        "pair_status_params" => PairStatusParams,
        "pair_status_result" => PairStatusResult,
        "pending_resource" => PendingResource,
        "prepared_effect" => PreparedEffect,
        "plugin_action_invoke_params" => PluginActionInvokeParams,
        "plugin_action_invoke_result" => PluginActionInvokeResult,
        "plugin_capabilities_params" => PluginCapabilitiesParams,
        "plugin_capabilities_result" => PluginCapabilitiesResult,
        "plugin_capability_evidence" => PluginCapabilityEvidence,
        "plugin_capability_grant" => PluginCapabilityGrant,
        "plugin_enable_params" => PluginEnableParams,
        "plugin_enable_result" => PluginEnableResult,
        "plugin_grant_params" => PluginGrantParams,
        "plugin_grant_result" => PluginGrantResult,
        "plugin_install_params" => PluginInstallParams,
        "plugin_install_result" => PluginInstallResult,
        "plugin_setup_params" => crate::catalogue::PluginSetupParams,
        "plugin_setup_result" => PluginInstallResult,
        "plugin_list_params" => PluginListParams,
        "plugin_list_result" => PluginListResult,
        "plugin_pin_params" => PluginPinParams,
        "plugin_pin_result" => PluginPinResult,
        "plugin_remove_params" => PluginRemoveParams,
        "plugin_remove_result" => PluginRemoveResult,
        "plugin_summary" => PluginSummary,
        "projection_delta" => ProjectionDelta,
        "projection_reset" => ProjectionReset,
        "projection_row_page" => ProjectionRowPage,
        "projection_snapshot" => ProjectionSnapshot,
        "proposed_grant" => ProposedGrant,
        "protocol_error" => ProtocolError,
        "push_delivery_ack" => PushDeliveryAck,
        "push_delivery_credential" => PushDeliveryCredential,
        "push_delivery_request" => PushDeliveryRequest,
        "push_installation_binding" => PushInstallationBinding,
        "push_registration_answer" => PushRegistrationAnswer,
        "push_registration_challenge" => PushRegistrationChallenge,
        "push_request" => PushRequest,
        "push_sender_record" => PushSenderRecord,
        "push_sender_renewal" => PushSenderRenewal,
        "push_sender_revocation" => PushSenderRevocation,
        "receipt" => Receipt,
        "receipt_response" => ReceiptResponse,
        "recovery_bundle" => RecoveryBundle,
        "recovery_kit" => RecoveryKit,
        "relay_consumption_ack" => RelayConsumptionAck,
        "relay_consumption_report" => RelayConsumptionReport,
        "relay_lease_ack" => RelayLeaseAck,
        "relay_lease_request" => RelayLeaseRequest,
        "request" => Request,
        "response" => Response,
        "resync_required" => ResyncRequired,
        "retrust_evidence" => RetrustEvidence,
        "revocation_acknowledgement" => RevocationAcknowledgement,
        "rich_method_table" => RichMethodTable,
        "revocation_barrier" => RevocationBarrier,
        "revocation_request" => RevocationRequest,
        "root_command_accepted_params" => RootCommandAcceptedParams,
        "root_command_accepted_result" => RootCommandAcceptedResult,
        "root_command_block_params" => RootCommandBlockParams,
        "root_command_block_result" => RootCommandBlockResult,
        "root_command_resolve_params" => RootCommandResolveParams,
        "root_command_resolve_result" => RootCommandResolveResult,
        "root_editor_busy_event" => EditorBusyEvent,
        "root_editor_enter_params" => RootEditorEnterParams,
        "root_editor_enter_result" => RootEditorEnterResult,
        "root_editor_fence" => EditorFence,
        "root_editor_fence_params" => RootEditorFenceParams,
        "root_editor_fence_publication" => FencePublication,
        "root_editor_fence_result" => RootEditorFenceResult,
        "root_editor_leave_params" => RootEditorLeaveParams,
        "root_editor_leave_result" => RootEditorLeaveResult,
        "root_eof_detach_params" => RootEofDetachParams,
        "root_eof_detach_result" => RootEofDetachResult,
        "root_launch_surface_changed" => LaunchSurfaceChanged,
        "sealed_envelope" => SealedEnvelope,
        "sealed_recovery_bundle" => SealedRecoveryBundle,
        "semantic_continuation" => SemanticContinuation,
        "service_request_signature" => ServiceRequestSignature,
        "session_attach_params" => SessionAttachParams,
        "session_attach_result" => SessionAttachResult,
        "session_close_params" => SessionCloseParams,
        "session_close_result" => SessionCloseResult,
        "session_create_params" => SessionCreateParams,
        "session_create_result" => SessionCreateResult,
        "session_describe_params" => SessionDescribeParams,
        "session_describe_result" => SessionDescribeResult,
        "session_description_provenance" => DescriptionProvenance,
        "session_description_setup" => DescriptionSetup,
        "session_detach_params" => SessionDetachParams,
        "session_detach_result" => SessionDetachResult,
        "session_glance_params" => SessionGlanceParams,
        "session_glance_result" => SessionGlanceResult,
        "session_list_params" => SessionListParams,
        "session_list_result" => SessionListResult,
        "session_open_params" => SessionOpenParams,
        "session_open_result" => SessionOpenResult,
        "session_read_params" => SessionReadParams,
        "session_read_result" => SessionReadResult,
        "session_ref" => SessionRef,
        "session_rename_params" => SessionRenameParams,
        "session_rename_result" => SessionRenameResult,
        "session_screen_preview_params" => SessionScreenPreviewParams,
        "session_screen_preview_result" => SessionScreenPreviewResult,
        "session_summary" => SessionSummary,
        "shell_launch_commands_list_params" => ShellLaunchCommandsListParams,
        "shell_launch_commands_list_result" => ShellLaunchCommandsListResult,
        "shell_launch_commands_remove_params" => ShellLaunchCommandsRemoveParams,
        "shell_launch_commands_remove_result" => ShellLaunchCommandsRemoveResult,
        "shell_launch_commands_save_params" => ShellLaunchCommandsSaveParams,
        "shell_launch_commands_save_result" => ShellLaunchCommandsSaveResult,
        "shell_launch_params" => ShellLaunchParams,
        "shell_launch_result" => ShellLaunchResult,
        "shell_launch_surface_params" => ShellLaunchSurfaceParams,
        "shell_launch_surface_result" => ShellLaunchSurfaceResult,
        "signed_archive_manifest" => SignedArchiveManifest,
        "sleep_inhibition_state" => SleepInhibitionState,
        "signed_client_bundle" => SignedClientBundle,
        "signed_host_bundle" => SignedHostBundle,
        "signed_relay_consumption_receipt" => SignedRelayConsumptionReceipt,
        "signed_relay_instance_registration" => SignedRelayInstanceRegistration,
        "stream_header" => StreamHeader,
        "sync_conflict_copy" => SyncConflictCopy,
        "sync_object_record" => SyncObjectRecord,
        "time_adapter_reading" => TimeAdapterReading,
        "time_checkpoint" => TimeCheckpoint,
        "terminal_geometry_transfer_params" => TerminalGeometryTransferParams,
        "terminal_resize_params" => TerminalResizeParams,
        "worker_descriptor" => WorkerDescriptor,
        "worker_launch_spec" => WorkerLaunchSpec,
        "worker_ready" => WorkerReady,
        "worker_rendezvous" => WorkerRendezvous,
        "worker_verify_challenge" => WorkerVerifyChallenge,
        "worker_verify_proof" => WorkerVerifyProof,
        // Transfers. The generated document sorts its own properties, so this block is appended
        // rather than interleaved.
        "agent_draft_add_attachment_params" => AgentDraftAddAttachmentParams,
        "agent_draft_add_attachment_result" => AgentDraftAddAttachmentResult,
        "attachment_contribution" => AttachmentContribution,
        "attachment_handle" => AttachmentHandle,
        "attachment_read_grant" => AttachmentReadGrant,
        "download_begin_params" => DownloadBeginParams,
        "download_begin_result" => DownloadBeginResult,
        "download_chunk_params" => DownloadChunkParams,
        "download_chunk_result" => DownloadChunkResult,
        "download_placement" => DownloadPlacement,
        "draft_create_params" => DraftCreateParams,
        "draft_create_result" => DraftCreateResult,
        "draft_discard_params" => DraftDiscardParams,
        "draft_discard_result" => DraftDiscardResult,
        "draft_read_params" => DraftReadParams,
        "draft_read_result" => DraftReadResult,
        "draft_record" => DraftRecord,
        "draft_update_params" => DraftUpdateParams,
        "draft_update_result" => DraftUpdateResult,
        "transfer_streams_params" => TransferStreamsParams,
        "transfer_streams_result" => TransferStreamsResult,
        "upload_begin_params" => UploadBeginParams,
        "upload_begin_result" => UploadBeginResult,
        "upload_cancel_params" => UploadCancelParams,
        "upload_cancel_result" => UploadCancelResult,
        "upload_chunk_params" => UploadChunkParams,
        "upload_chunk_result" => UploadChunkResult,
        "upload_finish_params" => UploadFinishParams,
        "upload_finish_result" => UploadFinishResult,
        "upload_status_params" => UploadStatusParams,
        "upload_status_result" => UploadStatusResult,
        // Project repositories and workspaces, appended for the same reason.
        "inclusion_preview" => InclusionPreview,
        "preview_entry" => PreviewEntry,
        "operation_record" => OperationRecord,
        "project_adopt_params" => ProjectAdoptParams,
        "project_adopt_result" => ProjectAdoptResult,
        "project_clone_params" => ProjectCloneParams,
        "project_clone_result" => ProjectCloneResult,
        "project_init_params" => ProjectInitParams,
        "project_init_result" => ProjectInitResult,
        "project_location_attach_params" => ProjectLocationAttachParams,
        "project_location_attach_result" => ProjectLocationAttachResult,
        "project_location_authorise_params" => ProjectLocationAuthoriseParams,
        "project_location_authorise_result" => ProjectLocationAuthoriseResult,
        "project_location_list_params" => ProjectLocationListParams,
        "project_location_list_result" => ProjectLocationListResult,
        "project_location_withdraw_params" => ProjectLocationWithdrawParams,
        "project_location_withdraw_result" => ProjectLocationWithdrawResult,
        "project_list_params" => ProjectListParams,
        "project_list_result" => ProjectListResult,
        "project_operation_cancel_params" => ProjectOperationCancelParams,
        "project_operation_cancel_result" => ProjectOperationCancelResult,
        "project_read_params" => ProjectReadParams,
        "project_read_result" => ProjectReadResult,
        "project_summary" => ProjectSummary,
        "workspace_create_params" => WorkspaceCreateParams,
        "workspace_create_result" => WorkspaceCreateResult,
        "workspace_list_params" => WorkspaceListParams,
        "workspace_list_result" => WorkspaceListResult,
        "workspace_read_params" => WorkspaceReadParams,
        "workspace_read_result" => WorkspaceReadResult,
        "workspace_remove_params" => WorkspaceRemoveParams,
        "workspace_remove_result" => WorkspaceRemoveResult,
        "workspace_summary" => WorkspaceSummary,
        // Immutable change sets: the captured version, its materialisations and the results
        // recorded against them, and the diff read, apply and revert contract. Appended for the
        // same reason: these are independent root messages that no earlier one refers to.
        "capture_count" => CaptureCount,
        "change_set_version_record" => ChangeSetVersionRecord,
        "change_set_version_summary" => ChangeSetVersionSummary,
        "changeset_capture_params" => ChangesetCaptureParams,
        "changeset_capture_result" => ChangesetCaptureResult,
        "changeset_materialize_params" => ChangesetMaterializeParams,
        "changeset_materialize_result" => ChangesetMaterializeResult,
        "changeset_read_params" => ChangesetReadParams,
        "changeset_read_result" => ChangesetReadResult,
        "process_boot" => ProcessBoot,
        "process_listing" => ProcessListing,
        "process_role" => ProcessRole,
        "process_standing" => ProcessStanding,
        "session_process" => SessionProcess,
        "command_result_state" => CommandResultState,
        "session_command_result_params" => SessionCommandResultParams,
        "session_command_result_result" => SessionCommandResultResult,
        "session_external_start_params" => SessionExternalStartParams,
        "session_external_start_result" => SessionExternalStartResult,
        "session_processes_params" => SessionProcessesParams,
        "session_processes_result" => SessionProcessesResult,
        "test_report" => TestReport,
        "test_reports_params" => TestReportsParams,
        "test_reports_result" => TestReportsResult,
        "diff_apply_params" => DiffApplyParams,
        "diff_apply_result" => DiffApplyResult,
        "diff_entry" => DiffEntry,
        "diff_read_params" => DiffReadParams,
        "diff_read_result" => DiffReadResult,
        "evidence_reference" => EvidenceReference,
        "materialisation_record" => MaterialisationRecord,
        "observed_path" => ObservedPath,
        "materialisation_result" => MaterialisationResult,
        // Agent contact: the questions an agent asks the person, the alerts it raises and the
        // installation of the skill that carries them. Appended for the same reason.
        "alert" => Alert,
        "alert_create_params" => AlertCreateParams,
        "alert_create_result" => AlertCreateResult,
        "answer_record" => AnswerRecord,
        "question" => Question,
        "question_answer" => QuestionAnswer,
        "question_answer_params" => QuestionAnswerParams,
        "question_cancel_own_params" => QuestionCancelOwnParams,
        "question_cancel_params" => QuestionCancelParams,
        "question_choice" => QuestionChoice,
        "question_create_params" => QuestionCreateParams,
        "question_create_result" => QuestionCreateResult,
        "question_event" => QuestionEvent,
        "question_own_result" => QuestionOwnResult,
        "question_read_own_params" => QuestionReadOwnParams,
        "question_read_params" => QuestionReadParams,
        "question_read_result" => QuestionReadResult,
        "question_resolve_result" => QuestionResolveResult,
        "question_source" => QuestionSource,
        "agent_tools_params" => AgentToolsParams,
        "agent_tools_install_result" => AgentToolsInstallResult,
        "agent_tools_remove_result" => AgentToolsRemoveResult,
        "agent_tools_status_result" => AgentToolsStatusResult,
        "change_manifest" => ChangeManifest,
        "change_operation" => ChangeOperation,
        "installed_file" => InstalledFile,
        // An agent's hook tells the host that the agent works, waits or is done, and what the host
        // journals when one agent's record changes. Appended for the same reason.
        "agent_signal_change" => AgentSignalChange,
        "agent_signal_notice" => AgentSignalNotice,
        "agent_signal_outcome" => AgentSignalOutcome,
        "agent_signal_set_params" => AgentSignalSetParams,
        "agent_signal_set_result" => AgentSignalSetResult,
        "agent_signal_state" => AgentSignalState,
        "signal_agent" => SignalAgent,
        // Pasting the path of an uploaded file into a session's terminal: the method's shapes
        // and the one table of the words it answers with. Appended for the same reason.
        "input_paste_path_params" => InputPastePathParams,
        "input_paste_path_result" => InputPastePathResult,
        "input_paste_read_params" => InputPasteReadParams,
        "input_paste_read_result" => InputPasteReadResult,
        "paste_outcome" => PasteOutcome,
        "paste_reason" => PasteReason,
        // Voice: the six method shapes, the voice grant's statement and the confirmation a
        // paired device signs on an unlocked screen. Appended for the same reason.
        "voice_action_plan" => VoiceActionPlan,
        "voice_confirmation_proof" => VoiceConfirmationProof,
        "voice_confirmation_request" => VoiceConfirmationRequest,
        "voice_context_params" => VoiceContextParams,
        "voice_context_result" => VoiceContextResult,
        "voice_context_selection" => VoiceContextSelection,
        "voice_context_send_params" => VoiceContextSendParams,
        "voice_context_send_result" => VoiceContextSendResult,
        "voice_context_state" => VoiceContextState,
        "voice_context_stop" => VoiceContextStop,
        "voice_control_arm" => VoiceControlArm,
        "voice_control_params" => VoiceControlParams,
        "voice_control_result" => VoiceControlResult,
        "voice_control_answer" => VoiceControlAnswer,
        "voice_end_reason" => VoiceEndReason,
        "voice_provider_close" => VoiceProviderClose,
        "voice_host_call_state" => VoiceHostCallState,
        "voice_host_refusal" => VoiceHostRefusal,
        "voice_news" => VoiceNews,
        "voice_news_item" => VoiceNewsItem,
        "voice_note" => VoiceNote,
        "voice_delegate_params" => VoiceDelegateParams,
        "voice_delegate_result" => VoiceDelegateResult,
        "voice_grant_params" => VoiceGrantParams,
        "voice_grant_result" => VoiceGrantResult,
        "voice_grant_statement" => VoiceGrantStatement,
        "voice_instructions" => VoiceInstructions,
        "voice_managed_terms" => VoiceManagedTerms,
        "voice_prepare_params" => VoicePrepareParams,
        "voice_prepare_provider" => VoicePrepareProvider,
        "voice_prepare_result" => VoicePrepareResult,
        "voice_rate" => VoiceRate,
        "voice_session_control" => VoiceSessionControl,
        "voice_session_descriptor" => VoiceSessionDescriptor,
        "voice_start_params" => VoiceStartParams,
        "voice_start_result" => VoiceStartResult,
        "voice_stop_params" => VoiceStopParams,
        "voice_stop_result" => VoiceStopResult,
        // Automation: the definitions, runs, node receipts, causal budgets, and five method shapes.
        "attention_notice_params" => AttentionNoticeParams,
        "causal_budget_summary" => CausalBudgetSummary,
        "edge_condition" => EdgeCondition,
        "node_output" => NodeOutput,
        "node_receipt_summary" => NodeReceiptSummary,
        "node_status" => NodeStatus,
        "request_review_params" => RequestReviewParams,
        "run_tests_params" => RunTestsParams,
        "shell_command_params" => ShellCommandParams,
        "workflow_action_kind" => WorkflowActionKind,
        "workflow_alert" => WorkflowAlert,
        "workflow_alert_kind" => WorkflowAlertKind,
        "workflow_deadlines" => WorkflowDeadlines,
        "workflow_definition" => WorkflowDefinition,
        "workflow_definition_summary" => WorkflowDefinitionSummary,
        "workflow_edge" => WorkflowEdge,
        "workflow_enable_params" => WorkflowEnableParams,
        "workflow_enable_result" => WorkflowEnableResult,
        "workflow_install_params" => WorkflowInstallParams,
        "workflow_install_result" => WorkflowInstallResult,
        "workflow_node" => WorkflowNode,
        "workflow_pause_params" => WorkflowPauseParams,
        "workflow_pause_result" => WorkflowPauseResult,
        "workflow_read_params" => WorkflowReadParams,
        "workflow_read_result" => WorkflowReadResult,
        "workflow_rearm_params" => WorkflowRearmParams,
        "workflow_rearm_result" => WorkflowRearmResult,
        "workflow_resource_scope" => WorkflowResourceScope,
        "workflow_run_params" => WorkflowRunParams,
        "workflow_run_result" => WorkflowRunResult,
        "workflow_run_status" => WorkflowRunStatus,
        "workflow_run_summary" => WorkflowRunSummary,
        "workflow_trigger" => WorkflowTrigger,
        // Pairing served end to end: the issuing owner's methods, the owner-confirmation methods,
        // the candidate's finish answer, the payload a short-code exchange relays through the
        // rendezvous room and the security event every completed pairing writes. Appended for the
        // same reason.
        "owner_confirmation_complete_params" => OwnerConfirmationCompleteParams,
        "owner_confirmation_complete_result" => OwnerConfirmationCompleteResult,
        "owner_confirmation_pending_params" => OwnerConfirmationPendingParams,
        "owner_confirmation_pending_result" => OwnerConfirmationPendingResult,
        "owner_confirmation_request_params" => OwnerConfirmationRequestParams,
        "owner_confirmation_request_result" => OwnerConfirmationRequestResult,
        "pair_cancel_params" => PairCancelParams,
        "pair_confirm_params" => PairConfirmParams,
        "pair_confirm_result" => PairConfirmResult,
        "pair_finish_result" => PairFinishResult,
        "pair_invite_params" => PairInviteParams,
        "pair_invite_result" => PairInviteResult,
        "pairing_security_event" => PairingSecurityEvent,
        "rendezvous_message" => RendezvousMessage,
        // External notification destinations: the credential one of them sends with, and the one
        // method that hands it to the host. Appended for the same reason.
        "delivery_destination_configure_params" => DeliveryDestinationConfigureParams,
        "delivery_destination_configure_result" => DeliveryDestinationConfigureResult,
        "delivery_destination_remove_params" => DeliveryDestinationRemoveParams,
        "delivery_destination_remove_result" => DeliveryDestinationRemoveResult,
        "delivery_destination_list_params" => DeliveryDestinationListParams,
        "delivery_destination_list_result" => DeliveryDestinationListResult,
        "delivery_destination_summary" => DeliveryDestinationSummary,
        "delivery_destination_kind" => DeliveryDestinationKind,
        "external_destination_kind" => ExternalDestinationKind,
        "delivery_destination_secret_set_params" => DeliveryDestinationSecretSetParams,
        "delivery_destination_secret_set_result" => DeliveryDestinationSecretSetResult,
        "network_proxy_login_set_params" => NetworkProxyLoginSetParams,
        "network_proxy_login_clear_params" => NetworkProxyLoginClearParams,
        "network_proxy_login_result" => NetworkProxyLoginResult,
        "voice_credential_set_params" => VoiceCredentialSetParams,
        "voice_credential_set_result" => VoiceCredentialSetResult,
        "voice_credential_remove_params" => VoiceCredentialRemoveParams,
        "voice_credential_remove_result" => VoiceCredentialRemoveResult,
        "voice_credential_forget_calls_params" => VoiceCredentialForgetCallsParams,
        "voice_credential_forget_calls_result" => VoiceCredentialForgetCallsResult,
        "voice_late_start" => VoiceLateStart,
        "voice_credential_kind" => VoiceCredentialKind,
        "destination_secret" => DestinationSecret,
        "destination_secret_kind" => DestinationSecretKind,
        "mail_account" => MailAccount,
        "mail_security" => MailSecurity,
        // Privacy mode: its two methods, the report both answer, and the notice and answer a
        // worker and its control daemon exchange. Appended for the same reason.
        "privacy_completion" => PrivacyCompletion,
        "privacy_disabled" => PrivacyDisabled,
        "privacy_exported" => PrivacyExported,
        "privacy_generation_ack" => PrivacyGenerationAck,
        "privacy_generation_notice" => PrivacyGenerationNotice,
        "privacy_kept" => PrivacyKept,
        "privacy_outstanding" => PrivacyOutstanding,
        "privacy_report" => PrivacyReport,
        "privacy_retained_delete_params" => PrivacyRetainedDeleteParams,
        "privacy_retained_delete_result" => PrivacyRetainedDeleteResult,
        "privacy_session" => PrivacySession,
        "privacy_session_standing" => PrivacySessionStanding,
        "privacy_set_params" => PrivacySetParams,
        "privacy_status_params" => PrivacyStatusParams,
        "privacy_unavailable" => PrivacyUnavailable,
        // This host's own sign-in to the managed account service, appended for the same reason.
        "account_attempt" => AccountAttempt,
        "account_report" => AccountReport,
        "account_sign_in_params" => AccountSignInParams,
        "account_sign_in_started" => AccountSignInStarted,
        "account_sign_out_params" => AccountSignOutParams,
        "account_signed_out" => AccountSignedOut,
        "account_state" => AccountState,
        "account_status_params" => AccountStatusParams,
        // The relay of a restore's reads of the managed storage service, appended for the same
        // reason.
        "backup_bundle" => BackupBundle,
        "backup_read_params" => BackupReadParams,
        "backup_read_result" => BackupReadResult,
        "backup_sign_in" => BackupSignIn,
        // Setting this host's backups up, appended for the same reason.
        "backup_enable_cause" => BackupEnableCause,
        "backup_enable_params" => BackupEnableParams,
        "backup_enable_result" => BackupEnableResult,
        "backup_host_keys" => BackupHostKeys,
        "backup_last_attempt" => BackupLastAttempt,
        "backup_setup_state" => BackupSetupState,
        "backup_status_params" => BackupStatusParams,
        "backup_status_result" => BackupStatusResult,
        "backup_storage_state" => BackupStorageState,
        "backup_storage_unread" => BackupStorageUnread,
        "backup_unusable" => BackupUnusable,
        // Moving the recovery bundle on after a restore, appended for the same reason.
        "backup_bundle_place" => BackupBundlePlace,
        "backup_bundle_write_params" => BackupBundleWriteParams,
        "backup_bundle_write_result" => BackupBundleWriteResult,
        // Session descriptions: the setup read and the two writes, the facts a worker keeps per
        // session and the request and page the control daemon reads them with. Appended for the
        // same reason.
        "description_completion" => DescriptionCompletion,
        "description_configure_params" => DescriptionConfigureParams,
        "description_download" => DescriptionDownload,
        "description_download_action" => DescriptionDownloadAction,
        "description_download_params" => DescriptionDownloadParams,
        "description_event" => DescriptionEvent,
        "description_event_kind" => DescriptionEventKind,
        "description_facts" => DescriptionFacts,
        "description_facts_page" => DescriptionFactsPage,
        "description_facts_request" => DescriptionFactsRequest,
        "description_repository" => DescriptionRepository,
        "description_setup_params" => DescriptionSetupParams,
        // The one effect that spends an owner confirmation of the host's clock. Appended for the
        // same reason.
        "host_clock_establish_params" => HostClockEstablishParams,
        "host_clock_establish_result" => HostClockEstablishResult,
        // The presence signers a security key makes: enrolling one on the owner's confirmation,
        // listing the ones that stand and removing one. Appended for the same reason.
        "owner_signer_enrol_params" => OwnerSignerEnrolParams,
        "owner_signer_enrol_result" => OwnerSignerEnrolResult,
        "owner_signer_list_params" => OwnerSignerListParams,
        "owner_signer_list_result" => OwnerSignerListResult,
        "owner_signer_remove_params" => OwnerSignerRemoveParams,
        "owner_signer_remove_result" => OwnerSignerRemoveResult,
        // Organisation policy on a host: opting in, presenting a membership lease, and the list that
        // reports what it holds. Appended for the same reason.
        "exclusive_management_event" => ExclusiveManagementEvent,
        "host_policy_confirm_params" => HostPolicyConfirmParams,
        "host_policy_confirm_result" => HostPolicyConfirmResult,
        "membership_present_params" => MembershipPresentParams,
        "membership_present_result" => MembershipPresentResult,
        "organisation_enrol_params" => OrganisationEnrolParams,
        "organisation_enrol_result" => OrganisationEnrolResult,
        "organisation_enrolment_view" => OrganisationEnrolmentView,
        "organisation_exclusive_set_params" => OrganisationExclusiveSetParams,
        "organisation_exclusive_set_result" => OrganisationExclusiveSetResult,
        "organisation_lease_view" => OrganisationLeaseView,
        "organisation_list_params" => OrganisationListParams,
        "organisation_list_result" => OrganisationListResult,
        "organisation_member_view" => OrganisationMemberView,
        "organisation_policy_apply_params" => OrganisationPolicyApplyParams,
        "organisation_policy_apply_result" => OrganisationPolicyApplyResult,
        "organisation_withdraw_params" => OrganisationWithdrawParams,
        // The newest backup generation this host's storage service accepted, for an owner's
        // device to keep. Appended for the same reason.
        "backup_checkpoint_params" => BackupCheckpointParams,
        "backup_checkpoint_result" => BackupCheckpointResult,
        "host_checkpoint" => HostCheckpoint,
        // The images a session's prompts carried, listed for a paired device. Appended for the
        // same reason.
        "session_images_params" => SessionImagesParams,
        "session_images_cursor" => SessionImagesCursor,
        "session_images_result" => SessionImagesResult,
        // Where this host looks for agent programs and what the look found: the report of the
        // person's search path and the read of each agent package. Appended for the same reason.
        "agent_admission" => AgentAdmission,
        "agent_program" => AgentProgram,
        "host_agent_programs_list_params" => HostAgentProgramsListParams,
        "host_agent_programs_list_result" => HostAgentProgramsListResult,
        "host_search_path_report_params" => HostSearchPathReportParams,
        "host_search_path_report_result" => HostSearchPathReportResult,
        "program_lookup" => ProgramLookup,
        "search_path_record" => SearchPathRecord,
        "search_path_source" => SearchPathSource,
        "agent_tools_install_user_params" => AgentToolsInstallUserParams,
        "agent_tools_install_user_result" => AgentToolsInstallUserResult,
        // The quiet item a program of a session raises: one web address for the owner's phone.
        // Appended for the same reason.
        "item_create_params" => ItemCreateParams,
        "item_create_result" => ItemCreateResult,
        "item_input" => ItemInput,
        "quiet_item" => QuietItem,
        "item_form" => ItemForm,
        // The file a program of a session offers the owner's phone: the two device methods and
        // the daemon's three calls to a worker. Appended for the same reason.
        "offer_begin_params" => OfferBeginParams,
        "offer_acknowledge_params" => OfferAcknowledgeParams,
        "offer_acknowledge_result" => OfferAcknowledgeResult,
        "offer_source_request" => OfferSourceRequest,
        "offer_source_answer" => OfferSourceAnswer,
        "offer_confirm_request" => OfferConfirmRequest,
        "offer_confirm_answer" => OfferConfirmAnswer,
        "offer_standing" => OfferStanding,
        "offer_close_request" => OfferCloseRequest,
        "offer_close_reason" => OfferCloseReason,
        "offer_close_answer" => OfferCloseAnswer,
    }
    properties.insert(
        "identifiers".to_owned(),
        identifier_vocabulary(&mut generator).to_value(),
    );
    let definitions = generator.take_definitions(true);
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "KalaReach protocol",
        "description": "Generated from the Rust wire types in crates/kr-protocol. Rust is canonical: edit the Rust types and regenerate. Every property below names one root message; $defs holds the referenced types.",
        "type": "object",
        "properties": Value::Object(properties),
        "$defs": Value::Object(definitions.into_iter().collect()),
    })
}

/// Registers every public identifier so consumers get a named type for each one.
///
/// Most identifiers are reachable from a root message, but not all of them are, and a consumer
/// that has to hand-write `WorkspaceId` has already lost the guarantee this package exists to
/// give. The synthetic root below names them all; the fields are optional because it is a
/// vocabulary, not a message.
fn identifier_vocabulary(generator: &mut SchemaGenerator) -> Schema {
    let mut properties = Map::new();
    macro_rules! vocabulary {
        ($($name:literal => $type:ty),+ $(,)?) => {
            $(properties.insert($name.to_owned(), generator.subschema_for::<$type>().to_value());)+
        };
    }
    vocabulary! {
        // The scalars every identifier is built from.
        "raw_uuid" => crate::scalars::Uuid,
        "raw_u64" => crate::scalars::U64,
        "raw_bytes" => crate::scalars::Bytes,
        "raw_timestamp_ms" => crate::scalars::TimestampMs,
        "raw_duration_ms" => crate::scalars::DurationMs,
        // The identity and object model.
        "account_id" => ids::AccountId,
        "action_id" => ids::ActionId,
        "action_window_id" => ids::ActionWindowId,
        "actor_id" => ids::ActorId,
        "agent_binding_revision" => ids::AgentBindingRevision,
        "action_token_id" => ids::ActionTokenId,
        "agent_thread_id" => ids::AgentThreadId,
        "agent_turn_id" => ids::AgentTurnId,
        "application_instance_id" => ids::ApplicationInstanceId,
        "approval_request_id" => ids::ApprovalRequestId,
        "archive_id" => ids::ArchiveId,
        "attachment_id" => ids::AttachmentId,
        "attachment_ordinal" => ids::AttachmentOrdinal,
        "attempt_id" => ids::AttemptId,
        "authority_revision" => ids::AuthorityRevision,
        "backup_generation" => ids::BackupGeneration,
        "backup_object_id" => ids::BackupObjectId,
        "boot_epoch" => ids::BootEpoch,
        "broker_binding_id" => ids::BrokerBindingId,
        "build_id" => ids::BuildId,
        "capability_id" => ids::CapabilityId,
        "capability_revision" => ids::CapabilityRevision,
        "causal_root_id" => ids::CausalRootId,
        "collapse_id" => ids::CollapseId,
        "change_set_id" => ids::ChangeSetId,
        "change_set_version" => ids::ChangeSetVersion,
        "clock_epoch" => ids::ClockEpoch,
        "confirmation_id" => ids::ConfirmationId,
        "connection_id" => ids::ConnectionId,
        "controller_generation" => ids::ControllerGeneration,
        "desktop_session_id" => ids::DesktopSessionId,
        "device_id" => ids::DeviceId,
        "device_key_revision" => ids::DeviceKeyRevision,
        "diagnostic_id" => ids::DiagnosticId,
        "draft_id" => ids::DraftId,
        "draft_revision" => ids::DraftRevision,
        "envelope_id" => ids::EnvelopeId,
        "environment_id" => ids::EnvironmentId,
        "event_sequence" => ids::EventSequence,
        "event_type" => ids::EventType,
        "gateway_connection_id" => ids::GatewayConnectionId,
        "geometry_epoch" => ids::GeometryEpoch,
        "grant_id" => ids::GrantId,
        "input_lease_epoch" => ids::InputLeaseEpoch,
        "input_sequence" => ids::InputSequence,
        "installation_id" => ids::InstallationId,
        "invitation_id" => ids::InvitationId,
        "launch_profile_id" => ids::LaunchProfileId,
        "machine_id" => ids::MachineId,
        "materialisation_id" => ids::MaterialisationId,
        "method_table_version" => ids::MethodTableVersion,
        "notification_id" => ids::NotificationId,
        "offer_id" => ids::OfferId,
        "organisation_id" => ids::OrganisationId,
        "pairing_event_sequence" => ids::PairingEventSequence,
        "pairing_sequence" => ids::PairingSequence,
        "payer_authorisation_id" => ids::PayerAuthorisationId,
        "plugin_id" => ids::PluginId,
        "presence_signer_id" => ids::PresenceSignerId,
        "pending_resource_id" => ids::PendingResourceId,
        "policy_key_revision" => ids::PolicyKeyRevision,
        "publisher_id" => ids::PublisherId,
        "project_repository_id" => ids::ProjectRepositoryId,
        "push_registration_id" => ids::PushRegistrationId,
        "push_sender_record_id" => ids::PushSenderRecordId,
        "push_sender_revision" => ids::PushSenderRevision,
        "question_id" => ids::QuestionId,
        "question_revision" => ids::QuestionRevision,
        "relay_instance_id" => ids::RelayInstanceId,
        "relay_lease_id" => ids::RelayLeaseId,
        "relay_lease_revision" => ids::RelayLeaseRevision,
        "relay_receipt_sequence" => ids::RelayReceiptSequence,
        "relay_region" => ids::RelayRegion,
        "relay_registration_revision" => ids::RelayRegistrationRevision,
        "relay_reservation_id" => ids::RelayReservationId,
        "remote_dispatch_lease_id" => ids::RemoteDispatchLeaseId,
        "repository_generation" => ids::RepositoryGeneration,
        "request_id" => ids::RequestId,
        "revocation_request_id" => ids::RevocationRequestId,
        "session_epoch" => ids::SessionEpoch,
        "session_id" => ids::SessionId,
        "source_event_handle" => ids::SourceEventHandle,
        "source_generation" => ids::SourceGeneration,
        "stream_cursor" => ids::StreamCursor,
        "stream_id" => ids::StreamId,
        "transfer_id" => ids::TransferId,
        "upstream_method" => ids::UpstreamMethod,
        "upstream_request_id" => ids::UpstreamRequestId,
        "voice_delegation_id" => crate::voice::VoiceDelegationId,
        "voice_session_id" => ids::VoiceSessionId,
        "workflow_id" => ids::WorkflowId,
        "workflow_run_id" => ids::WorkflowRunId,
        "workspace_id" => ids::WorkspaceId,
    }
    json_schema!({
        "type": "object",
        "description": "Every identifier in the identity and object model. This is a vocabulary rather than a message: it exists so each identifier has one named type.",
        "properties": Value::Object(properties)
    })
}

/// Builds the method and authority table as data.
///
/// Consumers that are not written in Rust read this file instead of re-deriving the table. Any
/// method that is not listed here is denied.
#[must_use]
pub fn method_authority_table() -> Value {
    json!({
        "description": "One exhaustive authority entry per method. Anything not listed is denied. Generated from crates/kr-protocol; do not edit by hand.",
        "method_count": REGISTRY.len(),
        "unlisted_methods_are_denied": true,
        "methods": REGISTRY,
    })
}

/// Returns every generated file as a name and its exact contents.
///
/// # Panics
///
/// Panics when a generated document cannot be serialised, which would mean a schema type is
/// malformed rather than a runtime condition.
#[must_use]
pub fn generated_files() -> Vec<(&'static str, String)> {
    vec![
        (SCHEMA_FILE_NAME, render(&protocol_schema())),
        (
            METHOD_AUTHORITY_FILE_NAME,
            render(&method_authority_table()),
        ),
    ]
}

fn render(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("generated JSON is serialisable");
    text.push('\n');
    text
}

/// Returns the schema of one type, for tests that assert a single shape.
#[must_use]
pub fn schema_for<T: JsonSchema>() -> Value {
    SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}
