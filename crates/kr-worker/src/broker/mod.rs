//! The trusted broker: the worker's own boundary between an upstream application and everything
//! that wants to say what that application is doing.
//!
//! Section 2 calls this a "serial dispatch broker", and the shape follows from that word. One lock
//! covers the whole of the broker's state **and its durable ledger**, and every decision that
//! depends on more than one part of them is one operation under that lock: check the grant, check
//! the binding revision, check the source is fresh, write the record, take the claim. Splitting
//! those would leave windows in which a check had passed and the thing it checked had already
//! changed, or in which memory was ahead of the ledger.
//!
//! Two orderings inside that lock are the whole durability contract.
//!
//! * **Validate, write, then apply.** Every state change is planned against the state as it is,
//!   written to the ledger conditionally on the state it expects to find, and only then applied in
//!   memory. A failed or racing write therefore leaves memory exactly as it was.
//! * **The dispatch marker is committed before the answer goes.** A crash between them leaves a
//!   record that says an answer may already have been sent, which is what stops a restart from
//!   sending a second one.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`agents`] | Which launched agent a process belongs to, and its binding, for the question ledger |
//! | [`arbitration`] | Pending resources, one resolution each, and what a reconciliation does |
//! | [`capability`] | The per-installation capability map and the probes behind it |
//! | [`component`] | The components the bindings' packages ship, and where each stands in the plugin runtime |
//! | [`endpoint`] | The bound local socket, and who the kernel says connected to it |
//! | [`error`] | The broker's refusals, each mapped to a stable protocol code |
//! | [`gateway`] | The core-declarative forwarding path, the closed rich table and reverse calls |
//! | [`host`] | Reverse operations, performed only through the host directory a session granted |
//! | [`ledger`] | The durable records, in the worker's own journal file |
//! | [`attach`] | Endpoint acceptance, launch authentication and the connection it becomes |
//! | [`bridge`] | The native bridge an application starts: its admission, and what it reports |
//! | [`duplex`] | One supervised owner per live connection: both directions, both queues |
//! | [`framing`] | How one connector's frames are wrapped and taken apart again |
//! | [`methods`] | The agent-state reads, the five agent mutations and the plugin action call |
//! | [`observation`] | What the worker offers the components of its bindings to observe, and what each has missed |
//! | [`listener`] | The private local endpoint, bridge registration and the pinned binary |
//! | [`process`] | Launched processes, their credentials and their immutable source frames |
//! | [`profiles`] | Launch profiles, the stale-launch refusal and one process per conversation |
//! | [`semantic`] | The observed entries, the consumed cursor and the gap an eviction leaves |
//! | [`tokens`] | Action tokens: issued per invocation, spent once |
//! | [`volatile`] | `native_only_volatile`: what is fenced, what continues, and the gap |
//!
//! What the broker will not do is as much of the contract as what it will. It does not let an
//! observation-only component create an approval. It does not believe a decoder that was not
//! granted trust for the exact package, method and projection schema it decoded. It does not let
//! the same source event become two resources. It does not paste a launch command into an
//! application that took the foreground. And it does not answer a request twice, whatever
//! becomes of its connection.

#[cfg(unix)]
pub mod adoption;
pub mod agents;
pub mod arbitration;
pub mod attach;
pub mod binder;
pub mod bridge;
pub mod capability;
pub mod catalogue;
#[cfg(feature = "testing")]
pub mod channel_fixture;
pub mod channel_prompt;
pub mod channels;
pub mod commands;
pub mod component;
pub mod connectors;
pub mod decoding;
pub mod duplex;
pub mod encode;
pub mod endpoint;
pub mod error;
pub mod framing;
pub mod gateway;
pub mod host;
pub mod host_claims;
pub mod image;
pub mod ledger;
pub mod listener;
pub mod methods;
pub mod observation;
pub mod prepare;
pub mod probe;
pub mod process;
pub mod profiles;
pub mod reading;
pub mod rebuild;
pub mod semantic;
#[cfg(any(unix, windows))]
pub mod server;
mod splice;
pub mod stream;
pub mod tokens;
pub mod volatile;
pub mod websocket;
pub mod window;
pub mod words;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kr_protocol::admission::ComponentState;
use kr_protocol::agent::AgentBindingState;
use kr_protocol::broker::{
    ActionName, ActionProvenance, ActionToken, ActionTokenClaim, BrokerGrant, BrokerGrants,
    CapabilityMap, DecodedProjection, DecoderLedgerEntry, DecodingTrust, InstanceCapabilityRecord,
    InstanceInvalidation, IntegrationMode, LaunchProfile, MAX_BROKER_REASON_LEN,
    MAX_RETAINED_SOURCE_BYTES,
};
use kr_protocol::gateway::{DownstreamRequestId, PendingKind, PendingResource, PendingState};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{
    ActorId, AgentBindingRevision, AgentThreadId, AgentTurnId, ApplicationInstanceId,
    BrokerBindingId, CapabilityId, GatewayConnectionId, LaunchProfileId, PendingResourceId,
    PluginId, PublisherId, SessionId, SourceEventHandle, SourceGeneration, StreamCursor,
    UpstreamMethod, UpstreamRequestId,
};
use kr_protocol::scalars::{Bytes, Digest256, Nullable, TimestampMs, Uuid};

pub use crate::broker::arbitration::{
    Arbitration, Claim, Pending, ReconcileScope, Transition, Transmitter,
};
pub use crate::broker::attach::{Attached, Ended, NativeGateway, NativeLaunch, TEARDOWN_DEADLINE};
pub use crate::broker::bridge::{
    AdmittedBridge, BridgeDeclaration, BridgeProcess, BridgeStream, BridgeSurface, HookReport,
    InstalledBridge, Observation, ObservedEvent, ThreadChange,
};
pub use crate::broker::capability::{CapabilityOwner, Probe};
pub use crate::broker::duplex::{
    CLIENT_REPLY_DEADLINE, Carried, Closure, Delivery, Dispatch, Duplex, LateClaim, LateHandle,
    LateVerdict, MAX_FORWARDED_CLIENT_REQUESTS, MAX_LATE_ANSWERS, MAX_QUEUED_BYTES,
    MAX_QUEUED_OBSERVATIONS, Observations, Observatory, Queued, ResourceTransition, Sink,
    UpstreamFailure, UpstreamReply, WRITE_DEADLINE,
};
pub use crate::broker::endpoint::{Accepted, BoundEndpoint, PeerIdentity, Stream};
pub use crate::broker::error::{BrokerError, Result};
pub use crate::broker::framing::{Framing, MAX_CLIENT_IDENTIFIER_BYTES};
pub use crate::broker::gateway::{
    Connection, ConnectionOrigin, Forwarded, Gateway, PreparedResponse, ReverseRequest,
    RichInvocation,
};
pub use crate::broker::host::{
    FileAccess, HostFiles, MAX_REVERSE_ANSWER_BYTES, MAX_REVERSE_IN_FLIGHT, MAX_REVERSE_READ_BYTES,
    MAX_REVERSE_WRITE_BYTES, REVERSE_DEADLINE,
};
pub use crate::broker::ledger::{
    BindingRecord, ClientIntent, ClientRequestOutcome, Ledger, TransitionCause, TransitionEvent,
    UnresolvedRecord,
};
pub use crate::broker::listener::{
    BridgeHello, ListenerAddress, Registration, reject_browser_origin,
};
pub use crate::broker::methods::{
    ActionInFlight, AdmittedAgainst, AnswerInFlight, Caller, MarkedAnswer, MutationAdmission,
    MutationInFlight, PendingTransmission, RegisteredAction, Responsible, SnapshotPart, SubmitGate,
    TakenAction, TakenMutation, UpstreamBody, UpstreamDispatch, UpstreamOutcome, UpstreamRequest,
    command, subject,
};
pub use crate::broker::process::{
    BrokerTransport, Credential, ManagedProcess, SourceFrame, TransportHandle,
};
pub use crate::broker::profiles::{
    ForegroundMark, LaunchIntent, LaunchReservation, ProfileStore, RegisteredLaunch,
    RegistrationRefused, new_profile_id,
};
pub use crate::broker::semantic::{
    Exhausted, GrantLowerBound, HistoryFilter, HistoryKind, ObservedUnder, Replay, SemanticLog,
    SnapshotCarried,
};
pub use crate::broker::tokens::{Invocation, TokenStore};
pub use crate::broker::volatile::{VolatileState, VolatileTransition};

/// Takes what one settlement came to, which is never a failure of the store.
///
/// A store that fails under a settlement raises the broker's fence where it fails, and the
/// settlement is kept in memory as a transition of the gap, which the recovery that commits the gap
/// commits: the broker's settlement methods do that rather than hand the failure back. What can
/// still come back is the resource having ended another way first (the upstream withdrew it, or a
/// reconciliation settled it) and then the state it ended in is already the truthful one, so there
/// is nothing left for the writer that is settling it to record.
pub(crate) fn settled<T>(outcome: Result<T>) {
    if let Err(error) = outcome {
        debug_assert!(
            !matches!(error, BrokerError::StoreFault { .. }),
            "a settlement kept in memory under the fence came back as a store failure: {error}"
        );
    }
}

/// How many source frames one instance holds while it waits for a decoder to read them.
///
/// A frame is released when it is consumed, so the bound is on what has not been interpreted. A
/// connector that never decodes anything is a connector whose oldest frames this host forgets
/// rather than a session whose memory grows for the rest of the day.
pub const MAX_RETAINED_FRAMES: usize = 64;

/// How many bytes of unconsumed source frames one instance holds.
pub const MAX_RETAINED_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// One installed package, as its installation names it: the package, its publisher and the
/// installed hash.
///
/// The hash is the digest of the package's manifest, and the manifest names every other file of
/// the package by digest, so the hash names the component too where the package ships one. Two
/// packages are one package only when all three agree: the same identifier at other bytes, or from
/// another publisher, is another package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageIdentity {
    /// The package.
    pub plugin_id: PluginId,
    /// Its publisher.
    pub publisher_id: PublisherId,
    /// The installed package's hash.
    pub package_digest: Digest256,
}

impl PackageIdentity {
    /// Returns the package a decoder entry records as the one that interpreted its request.
    #[must_use]
    pub fn of_entry(entry: &DecoderLedgerEntry) -> Self {
        Self {
            plugin_id: entry.plugin_id.clone(),
            publisher_id: entry.publisher_id.clone(),
            package_digest: entry.package_digest,
        }
    }

    /// Names the package for a person: its identifier and its publisher.
    fn name(&self) -> String {
        format!("{} from {}", self.plugin_id, self.publisher_id)
    }

    /// Names the package for a person beside another it is being told apart from, saying so when
    /// the two differ only in their bytes.
    fn beside(&self, other: &Self) -> String {
        if self.plugin_id == other.plugin_id && self.publisher_id == other.publisher_id {
            format!("{} at other bytes", self.name())
        } else {
            self.name()
        }
    }
}

/// One component bound to one application instance.
#[derive(Clone, Debug)]
pub struct Binding {
    /// The binding.
    pub binding_id: BrokerBindingId,
    /// The instance it observes or acts on.
    pub application_instance_id: ApplicationInstanceId,
    /// The package the component came from.
    pub plugin_id: PluginId,
    /// That package's publisher, shown beside anything this binding produced.
    pub publisher_id: PublisherId,
    /// The installed package's hash: the digest of its manifest, which names the component and
    /// every other file of the package by digest.
    pub package_digest: Digest256,
    /// The three grants, held separately.
    pub grants: BrokerGrants,
    /// Which streams the `Observation` grant lets a component be offered.
    ///
    /// Not persisted: no decision reads a binding row back, and a binding is made again from the
    /// admissions the worker holds.
    pub streams: binder::Streams,
    /// The decoding trust, where the binding has any.
    pub trust: Option<DecodingTrust>,
    /// The actions this package registered, by name.
    pub actions: BTreeMap<ActionName, RegisteredAction>,
    /// Why this binding's rich capabilities are disabled, where they are: a component fault, a
    /// revocation under the policy that disables at the next admission, or the binding's ending.
    ///
    /// Native forwarding is untouched by this. Section 11: "A Wasm fault disables the affected
    /// rich capabilities; it cannot stall or discard otherwise valid native traffic."
    pub rich_disabled: Option<String>,
    /// The release this binding holds, where it was made from admissions.
    pub release: Option<kr_protocol::admission::LiveRelease>,
    /// The generation of its package's repository that the admissions it was made from carried,
    /// where it was made from admissions.
    pub repository_generation: Option<kr_protocol::ids::RepositoryGeneration>,
    /// True once the binding is due to end at its next admission boundary.
    pub ending: bool,
    /// The admissions frame it was bound at, or last changed at, where it was made from them.
    pub frame: Option<kr_protocol::admission::FrameId>,
    /// The program it was bound to, where it was made from admissions.
    pub executable: Option<crate::broker::ledger::BoundExecutable>,
    /// The immutable connector checked when this binding was admitted.
    connector: Option<Arc<connectors::InstalledConnector>>,
    /// The digest of its package's connector table, where the package has one.
    pub connector_digest: Option<Digest256>,
    /// True while its rich capabilities are disabled because the release it holds was revoked,
    /// which a revocation that no longer stands lifts; a fault's disabling it does not.
    pub revocation_disabled: bool,
    /// True while the release this binding holds stands revoked under a policy that disables it,
    /// whatever else disabled its rich capabilities before or since. Only a revocation that no
    /// longer stands clears it: a component's fault neither sets nor clears it.
    pub revoked: bool,
    /// The component its package ships, as the admissions named it when the binding was made.
    pub component: Option<component::BoundComponent>,
    /// How the package contributes attachments, as its manifest declares it, where it does.
    pub attachments: Option<kr_plugin_sdk::effect::AttachmentContribution>,
}

impl Binding {
    /// Returns the package this binding runs.
    #[must_use]
    pub fn package(&self) -> PackageIdentity {
        PackageIdentity {
            plugin_id: self.plugin_id.clone(),
            publisher_id: self.publisher_id.clone(),
            package_digest: self.package_digest,
        }
    }

    /// Returns true when this binding may decode the named method into a pending resource.
    ///
    /// Three things must hold together: the approval-interpreter grant, a recorded trust record,
    /// and that record covering this exact method. Any one of them alone would let a component
    /// that was trusted for something else interpret this.
    #[must_use]
    pub fn may_decode(&self, method: &UpstreamMethod) -> bool {
        self.rich_disabled.is_none() && self.trusted_to_decode(method)
    }

    /// Returns true when this binding may encode an answer to the named method.
    #[must_use]
    pub fn may_encode(&self, method: &UpstreamMethod) -> bool {
        self.may_decode(method) && self.trusted_to_encode(method)
    }

    /// Returns true when the grants and the trust record this binding holds cover decoding the
    /// named method, whether or not its rich capabilities are disabled.
    fn trusted_to_decode(&self, method: &UpstreamMethod) -> bool {
        self.grants.holds(BrokerGrant::ApprovalInterpreter)
            && self
                .trust
                .as_ref()
                .is_some_and(|trust| trust.covers(method))
    }

    /// Returns true when the grants and the trust record this binding holds cover answering the
    /// named method, whether or not its rich capabilities are disabled.
    ///
    /// What an owner withdraws or a narrower installation takes away is this. A revocation or a
    /// fault disables the binding's rich capabilities and lets what it already admitted finish.
    pub(crate) fn trusted_to_encode(&self, method: &UpstreamMethod) -> bool {
        self.trusted_to_decode(method)
            && self
                .trust
                .as_ref()
                .is_some_and(|trust| trust.may_encode_response)
    }
}

/// Why rich mutations are suspended while nothing reads which conversation a gateway-served
/// terminal has selected.
///
/// A terminal behind the gateway can start, resume, fork and leave conversations. The gateway
/// reads the thread out of the frames the connector's table names (see [`stream`]), and until a
/// reply from the server has named one, the binding names no thread and nothing vouches for one.
pub const THREAD_NOT_READ: &str = "the terminal's conversation is not read from its stream, so \
                                   which thread it has selected is unknown";

/// How the reason rich mutations wait begins when the conversation the terminal selected cannot be
/// taken, because another live execution owns it or for another cause, which follows after a
/// colon.
pub const CONVERSATION_NOT_BOUND: &str =
    "the conversation the terminal selected cannot be bound here";

/// What the broker holds that says what a session's application is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApplicationFacts {
    /// A request is waiting for a decision: an approval, interpreted, that can still be answered.
    pub approval_pending: bool,
    /// An instance is running a turn.
    pub turn_running: bool,
    /// When the earliest of the waiting approvals that has a deadline stops being answerable,
    /// where one has.
    pub next_deadline: Option<TimestampMs>,
}

/// One managed application instance.
#[derive(Debug)]
pub struct Instance {
    /// The instance.
    pub application_instance_id: ApplicationInstanceId,
    /// The process, where this host launched one.
    pub process: Option<ManagedProcess>,
    /// The application server this host started for the process, where it started one: a process
    /// below it is placed under this instance, as one below the process is.
    pub backend: Option<ProcessStartIdentity>,
    /// Set from the moment a server is to be started for the instance until it is recorded as
    /// [`Instance::backend`], or the start is given up.
    ///
    /// The conversations the instance holds are not free for another session while a server it
    /// started may be running, so an instance that ends in this interval keeps them.
    server_starting: bool,
    /// How the retirement of the server named by [`Instance::backend`] ended, once it has: whether
    /// nothing it started was left running, something was, or that could not be told.
    ///
    /// The conversations the instance held are not free for another session until then, and not
    /// then unless the answer is [`server::Emptiness::Empty`].
    server_retired: Option<server::Emptiness>,
    /// The process an adoption found running this instance, where one did.
    ///
    /// It places the questions that process and the ones it starts ask, and does nothing else: it
    /// is no managed process, so it holds no credential, authenticates no connection and admits no
    /// bridge. Detection never creates a gateway after the fact.
    pub observed: Option<ProcessStartIdentity>,
    /// The revision that advances when the upstream owner or selected thread changes.
    pub binding_revision: AgentBindingRevision,
    /// The generation of the source frames this instance is producing.
    ///
    /// It lives here rather than on the process, so an instance the host did not launch still gets
    /// a new generation when its binding changes.
    pub source_generation: SourceGeneration,
    /// The upstream's own conversation identifier, where it exposes one.
    pub thread_id: Option<AgentThreadId>,
    /// A departure can name the selected thread after privacy has changed.
    thread_mark: observation::PrivacyMark,
    /// The turn currently running, where one is.
    pub turn_id: Option<AgentTurnId>,
    /// Where privacy mode stood when the stream first said each of the newest turns began.
    ///
    /// The agent's words of a turn are kept only when privacy mode has not changed since, as an
    /// entry a hook reported is. A turn that something else reported, or whose record fell out,
    /// has none, and its words are not kept. See [`stream::TurnMarks`] for what the record keeps and
    /// where it ends.
    turn_marks: stream::TurnMarks,
    /// How this instance is integrated.
    pub mode: IntegrationMode,
    /// The profile it was launched under.
    pub profile_id: Option<LaunchProfileId>,
    /// Why rich mutations are suspended, while they are.
    pub rich_suspension: Option<String>,
    /// Set from the launch of a gateway-served instance until a reply from the server names the
    /// conversation the terminal selected: nothing else reads which conversation the terminal
    /// behind its gateway is in.
    ///
    /// It is a reason of its own: the unclassified-method suspension above is overwritten by the
    /// next unclassified method and lifted by [`Broker::resume_rich_mutations`], and this one is
    /// lifted by neither. A conversation the terminal leaves brings it back.
    pub thread_unread: Option<&'static str>,
    /// What this instance's stream says about the terminal's conversation: the selecting requests
    /// in flight, what became of the last one, and the unlisted frames still unaccounted for.
    pub stream: stream::StreamState,
    /// What carries a prepared operation to this instance's upstream, where anything does.
    dispatch: Option<std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>>,
    /// What this instance has been observed doing, and the cursor a reader replays from.
    semantic: crate::broker::semantic::SemanticLog,
    /// Message completions for older clients. Production code must leave these empty.
    commands: Vec<kr_protocol::agent::AgentCommand>,
    /// The unconsumed source frames the broker is holding for this instance's decoders.
    frames: BTreeMap<SourceEventHandle, RetainedFrame>,
    /// The order those frames arrived in, so the oldest is the one that goes.
    frame_order: std::collections::VecDeque<SourceEventHandle>,
    /// How many bytes those frames hold.
    frame_bytes: usize,
    /// What this instance's native bridge has reported about its threads.
    bridge: crate::broker::bridge::BridgeThreads,
    /// The directory this instance's upstream may ask this host to read or write in, where one is
    /// granted.
    ///
    /// Absent is the default and the safe one: every reverse file operation is then refused with a
    /// reason, and nothing is opened.
    host_files: Option<std::sync::Arc<HostFiles>>,
}

/// A server that is being started for an instance, and has not been recorded yet.
///
/// Dropping it before [`ServerStart::recorded`] gives the start up: no server exists, and the
/// conversations the instance holds are no longer held for one.
#[derive(Debug)]
#[must_use = "dropping it gives the start up"]
pub struct ServerStart<'a> {
    broker: &'a Broker,
    application_instance_id: ApplicationInstanceId,
    recorded: bool,
}

impl ServerStart<'_> {
    /// Says the server exists and is where its ending finds it, which retires it and settles the
    /// hold on the conversations from here.
    pub fn recorded(mut self) {
        self.recorded = true;
    }
}

impl Drop for ServerStart<'_> {
    fn drop(&mut self) {
        if !self.recorded {
            self.broker.server_not_started(self.application_instance_id);
        }
    }
}

/// The host's claims of an instance that has ended while a server started for it was still to be
/// retired.
#[derive(Debug)]
struct RetiringServer {
    instance: ApplicationInstanceId,
    /// The server, or none while it was being started and is not recorded yet.
    server: Option<ProcessStartIdentity>,
    claims: Vec<crate::broker::host_claims::HostClaim>,
}

impl RetiringServer {
    fn is(&self, instance: ApplicationInstanceId, server: Option<&ProcessStartIdentity>) -> bool {
        self.instance == instance && self.server.as_ref() == server
    }
}

/// What an instance that is leaving has of a server that ran against its conversations.
#[derive(Debug)]
enum ServerOf {
    /// None was started.
    None,
    /// One is being started, and is not recorded yet.
    Starting,
    /// One is recorded, and its retirement is not over.
    Running(ProcessStartIdentity),
    /// Its retirement is over, and found this.
    Retired(server::Emptiness),
}

impl ServerOf {
    fn of(instance: &Instance) -> Self {
        match (
            &instance.backend,
            instance.server_starting,
            instance.server_retired,
        ) {
            (Some(_), _, Some(emptiness)) => Self::Retired(emptiness),
            (Some(server), _, None) => Self::Running(server.clone()),
            (None, true, _) => Self::Starting,
            (None, false, _) => Self::None,
        }
    }
}

/// One source frame the broker holds, with the package whose table recorded it.
#[derive(Debug)]
struct RetainedFrame {
    /// The frame.
    frame: SourceFrame,
    /// The package whose table the recording connection read it with, where a connection did.
    ///
    /// A request belongs to that package, and only that package's decoder gives it a meaning. It
    /// is kept with the frame rather than read from the connection later, so a connection that
    /// closes changes nothing about whose request this is.
    recorder: Option<PackageIdentity>,
}

impl Instance {
    /// Returns what an entry observed now is observed under.
    #[must_use]
    pub fn observed_under(&self) -> ObservedUnder {
        ObservedUnder {
            binding_revision: self.binding_revision,
            turn_id: self.turn_id.clone(),
        }
    }

    /// Records one entry about this instance's own binding, under what it is observed under now.
    ///
    /// A history that has given every entry number it has takes no more: the entry is lost, and
    /// the transition it describes is not.
    fn note_thread(
        &mut self,
        kind: HistoryKind,
        text: &str,
        now: TimestampMs,
        privacy: observation::PrivacyMark,
    ) {
        let under = self.observed_under();
        let mark = privacy.with_source(self.thread_mark);
        let _ = self.semantic.append_reported(kind, text, now, under, mark);
    }

    /// Returns what an entry is observed under when the application reported it about `thread`
    /// from a hook the kernel says started at `started`.
    ///
    /// The revision is the one in force when the entry is recorded. The turn is the one running in
    /// the selected thread, and a report names it only when it can be of the current revision's
    /// time: a report about another thread, or from a hook that started before the report that
    /// began the current revision, can arrive after the selection has moved on, and the turn that
    /// is running is not its own. Such an entry names no turn. A report that is of the current
    /// revision's time names the turn running when it is recorded, which is not placed any
    /// closer than that. Where the platform keeps no start time for the hook, a report about the
    /// selected thread is taken as of the current revision's time. A report cannot name a
    /// turn that started under a different privacy mark.
    #[must_use]
    pub fn observed_under_report(
        &self,
        thread: &AgentThreadId,
        started: Option<u64>,
        privacy: observation::PrivacyMark,
    ) -> ObservedUnder {
        let under = self.observed_under();
        let turn_mark = under
            .turn_id
            .as_ref()
            .and_then(|turn| self.turn_marks.of(turn));
        if self.thread_id.as_ref() == Some(thread)
            && !self.bridge.started_before_revision(started)
            && turn_mark.is_none_or(|mark| mark == privacy)
        {
            under
        } else {
            ObservedUnder {
                turn_id: None,
                ..under
            }
        }
    }

    /// Returns the binding state a client reads.
    #[must_use]
    pub fn state(&self) -> AgentBindingState {
        AgentBindingState {
            binding_revision: self.binding_revision,
            thread_id: Nullable::from(self.thread_id.clone()),
            turn_id: Nullable::from(self.turn_id.clone()),
            profile_id: Nullable::from(self.profile_id.clone()),
            mode: self.mode,
            rich_mutations_suspended: self.suspension_reason().is_some(),
            suspension_reason: Nullable::from(self.suspension_reason().map(str::to_owned)),
        }
    }

    /// Why rich mutations are suspended, while they are: the reason one was placed with, or else
    /// this instance's native bridge not being able to vouch for its thread, or else the stream of
    /// a gateway-served terminal not saying which conversation it is in (a selection in flight or
    /// of unknown outcome), or else nothing reading the thread it has selected. One reason is
    /// named, the first of those that holds.
    ///
    /// The bridge's reason, the stream's and the unread thread are each their own. Lifting a
    /// suspension placed here lifts none of them, and none settling lifts one placed here.
    #[must_use]
    pub fn suspension_reason(&self) -> Option<&str> {
        self.rich_suspension
            .as_deref()
            .or_else(|| self.bridge.suspension())
            .or_else(|| self.stream.reason())
            .or(self.thread_unread)
    }

    /// Holds one frame, with the package whose table recorded it, forgetting the oldest
    /// unconsumed ones if it must.
    fn retain(&mut self, frame: SourceFrame, recorder: Option<PackageIdentity>) {
        self.frame_bytes = self.frame_bytes.saturating_add(frame.bytes().len());
        self.frame_order.push_back(frame.handle.clone());
        self.frames
            .insert(frame.handle.clone(), RetainedFrame { frame, recorder });
        while self.frames.len() > MAX_RETAINED_FRAMES || self.frame_bytes > MAX_RETAINED_FRAME_BYTES
        {
            let Some(oldest) = self.frame_order.pop_front() else {
                break;
            };
            self.release(&oldest);
        }
    }

    /// Forgets one frame, because it has been consumed or evicted.
    fn release(&mut self, handle: &SourceEventHandle) {
        if let Some(held) = self.frames.remove(handle) {
            self.frame_bytes = self.frame_bytes.saturating_sub(held.frame.bytes().len());
        }
        self.frame_order.retain(|held| held != handle);
    }

    /// Advances the source generation and forgets the frames of the execution that has gone.
    fn advance_generation(&mut self) {
        self.source_generation =
            SourceGeneration::new(self.source_generation.get().saturating_add(1));
        self.frames.clear();
        self.frame_order.clear();
        self.frame_bytes = 0;
    }
}

/// One resource's single transmission, reserved, with the answer that will go.
///
/// It is made only inside [`Broker::admit_approval`], which takes the claim and the reservation
/// together, so a caller holding one holds the resource's only remaining way to be answered. The
/// durable marker follows it rather than accompanying it: `record_approval` writes the marker
/// immediately before the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchAdmission {
    /// The resource being answered, as it stands.
    pub resource: PendingResource,
    /// The decision, checked against the ones the request offered.
    pub option_id: String,
    /// The upstream method the original request named.
    pub method: UpstreamMethod,
    /// The upstream's own identifier for it.
    pub upstream_request_id: UpstreamRequestId,
    /// The gateway connection the answer goes out on, which namespaces its identifier.
    pub connection: GatewayConnectionId,
    /// The answer itself, prepared by the core from that connection's qualified table.
    pub response: crate::broker::gateway::PreparedResponse,
    /// How this answer reaches the upstream, and therefore how it is recorded.
    ///
    /// Section 12 requires every action to record its provenance. It follows the kind of
    /// connection the answer goes by: a gateway connection reaches the upstream over its typed
    /// protocol, so its answer is a typed result, and a channel is the host's own authenticated
    /// bridge, so its answer is a bridge response. The app may also offer a terminal convenience,
    /// and that one records itself as terminal input and never as this.
    pub provenance: ActionProvenance,
}

/// The native client's own answer, admitted to be forwarded once.
///
/// It exists only as the return value of [`Broker::admit_native_answer`], which commits the
/// durable marker and takes the resource's one transmission admission before it hands one out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeAnswer {
    /// The namespaced identifier this answer resolves.
    pub request: DownstreamRequestId,
    /// The resource it answers.
    pub resource_id: PendingResourceId,
    /// The bytes to forward, exactly as the native client wrote them.
    pub frame: Vec<u8>,
}

/// What the broker made of one request frame the upstream sent.
#[derive(Debug)]
pub enum UpstreamArrival {
    /// A request or notification for the native client, recorded before it is forwarded.
    Forward {
        /// What the core read the frame as.
        forwarded: Forwarded,
        /// The resource it was recorded as, when it expects a response.
        resource: Option<PendingResource>,
    },
    /// A request this host performs itself, recorded with its one answer already admitted.
    Reverse(ReverseAdmission),
}

/// One reverse request this host recorded and admitted to answer itself.
///
/// It exists only as what [`Broker::receive_upstream`] returns for a request the connection's own
/// pinned table names as a reverse operation. The record, the decision about what to do and the
/// resource's one admission to answer are taken together under the broker's lock, with the marker
/// committed, so no native or rich writer can answer the request and nothing of the operation has
/// happened yet. The caller performs what [`ReverseAdmission::plan`] says, away from any reader,
/// and reports the answer's fate through [`Broker::reverse_answered`].
#[derive(Debug)]
pub struct ReverseAdmission {
    /// The request, the site it runs at and how its answer is recorded.
    pub reverse: ReverseRequest,
    /// The resource the request was recorded as.
    pub resource_id: PendingResourceId,
    /// What this host decided to do about it before the admission was taken.
    pub plan: crate::broker::host::Plan,
    /// The members of this connection's frames the answer is written with.
    pub shape: crate::broker::host::AnswerShape,
}

/// One request of the native client's, admitted to be forwarded to its own upstream.
///
/// It exists only as the return value of [`Broker::admit_client_request`], which classifies the
/// method, retains the bytes as a source event, records the intent and suspends this instance's
/// rich mutations for a method the table does not classify — all before anything is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientRequest {
    /// This host's own record of the request.
    intent_id: Uuid,
    /// True when the intent's row was written, so there is a row for its outcome to settle.
    ///
    /// A request admitted while the journal was faulted lived in the gap: it was carried and never
    /// written, and there is no row for what became of it to be written into.
    recorded: bool,
    /// The instance it is going to.
    pub application_instance_id: ApplicationInstanceId,
    /// The binding revision in force when it was admitted.
    pub binding_revision: AgentBindingRevision,
    /// The method the client named.
    pub method: UpstreamMethod,
    /// How the connection's own pinned table classified it.
    pub classification: kr_protocol::gateway::NativeClassification,
    /// The source event the client's own bytes were retained as.
    pub source: SourceEventHandle,
    /// True when admitting it suspended this instance's rich mutations.
    pub suspends_rich_mutations: bool,
    /// The identifier it stays open under, while the broker waits for its reply because the reply
    /// says something about the terminal's conversation.
    open: Option<UpstreamRequestId>,
}

/// One draft as it stood when an invocation was admitted against it.
///
/// The control daemon owns the draft, so the worker reads it before the admission and the
/// admission binds to what was read. What the effect plan is checked against is the draft the
/// invocation was admitted for and not whatever the store answers a moment later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftSnapshot {
    /// The draft.
    pub draft_id: kr_protocol::ids::DraftId,
    /// Its revision when the snapshot was taken.
    pub revision: kr_protocol::scalars::U64,
    /// The attachment an offer claimed from the draft, where the invocation is an offer.
    pub attachment: Option<ClaimedAttachment>,
}

/// The one attachment an offer claimed, and the narrow read grant that came with the claim, as the
/// frame to the upstream names them.
///
/// The file's original name is not here. It is metadata the upstream is not given: the grant's path
/// ends in the transfer's identifier and, at most, one extension from the closed list the storage
/// keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedAttachment {
    /// The transfer the attachment is.
    pub transfer_id: kr_protocol::ids::TransferId,
    /// The media type the upload declared.
    pub media_type: String,
    /// The exact size of the file.
    pub byte_len: kr_protocol::scalars::U64,
    /// The digest of the file's bytes, which the receiver checks what it reads against.
    pub content_digest: kr_protocol::scalars::Digest256,
    /// The environment-local path the grant lets the receiver read.
    pub path: String,
    /// When the grant expires.
    pub expires_at_ms: kr_protocol::scalars::TimestampMs,
    /// The environment the grant is valid in.
    pub environment_id: kr_protocol::ids::EnvironmentId,
}

/// How many transitions one replay page carries at most.
pub const MAX_REPLAY_EVENTS: usize = 256;

/// How many bytes of transition one replay page carries at most.
pub const MAX_REPLAY_BYTES: usize = 1024 * 1024;

/// Where a consumer of this broker's transitions is, and which stream those numbers belong to.
///
/// A sequence alone is not a position. It is unique inside one generation and reused across two,
/// because a stretch the journal could not take spends numbers that the next process hands out
/// again. Carrying the generation with the sequence is what makes a saved position readable after
/// a restart: the same generation means the number can be compared, and a different one means the
/// consumer is holding a position in a stream that no longer exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayCursor {
    /// The generation those sequence numbers were issued in.
    pub generation: u64,
    /// The last position the consumer accounted for.
    pub sequence: u64,
}

/// One bounded page of what a consumer missed, and what it must do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionReplay {
    /// The recovered transitions, in stream order.
    pub events: Vec<crate::broker::ledger::TransitionEvent>,
    /// Where this page ends, to continue from.
    pub cursor: ReplayCursor,
    /// True when the cursor named another generation and this page starts the stream again.
    pub reset: bool,
    /// The highest position after the cursor that was announced and never recorded, when there
    /// is one: everything up to it that no page returns is lost.
    ///
    /// A position rather than a flag, so a consumer that has already reported a loss can tell it
    /// from a new one. No page ever returns what was lost, so every later page from below it
    /// still names it.
    pub lost_through: Option<u64>,
    /// True when the backlog continues after this page.
    pub more: bool,
}

/// How many resources one snapshot page carries at most.
pub const MAX_SNAPSHOT_RESOURCES: usize = MAX_REPLAY_EVENTS;

/// What this broker holds now, with the position that state is current at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceSnapshot {
    /// The position the state below is current at.
    pub cursor: ReplayCursor,
    /// Every resource the broker is still arbitrating, in identifier order.
    pub resources: Vec<PendingResource>,
}

/// What a transition does when the store fails under its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnStoreFault {
    /// It happens anyway, in memory, as a transition of the gap.
    ///
    /// Native traffic keeps its in-memory arbitration, and the record of something that has
    /// already happened (an answer that went, a request the upstream withdrew, a claim given
    /// back, a request settled because its connection ended) follows what happened rather than
    /// being refused after the fact.
    CarryOn,
    /// It is refused, when the store fails under it and while the fence is up.
    ///
    /// New rich work and the recovery pass's reconciliation are never taken without their record,
    /// and while the fence is up nothing is recorded, so neither is taken then at all.
    Refuse,
}

/// The broker's whole state and its ledger, behind one lock.
#[derive(Debug)]
struct BrokerState {
    session_id: SessionId,
    /// The session's journal condition, which the receipt path reads too.
    ///
    /// It is applied before every decision taken under this lock, and this broker's own store
    /// failures are reported into it where they happen.
    health: std::sync::Arc<crate::persistence::fault::JournalHealth>,
    /// How many of the condition's faults this broker has applied.
    ///
    /// A fault the journal recovered from before this broker decided anything is still a fault:
    /// the native work carried through it went unrecorded all the same. Comparing this with the
    /// condition's own count is what finds one the condition no longer shows.
    faults_applied: u64,
    ledger: Ledger,
    gateway: Gateway,
    instances: BTreeMap<ApplicationInstanceId, Instance>,
    bindings: BTreeMap<BrokerBindingId, Binding>,
    tokens: TokenStore,
    profiles: ProfileStore,
    /// The host's claims on the conversations of instances that have ended and whose servers are
    /// still being retired, or still being started, by instance and server.
    ///
    /// A conversation is free for another session when what runs against it is gone, and an
    /// instance's end comes first: a server that ignores the end of its input runs on for the
    /// whole of its retirement. The claims are dropped when the retirement is over.
    retiring: Vec<RetiringServer>,
    /// The claims on conversations whose servers could not be ended. They are held until this
    /// worker ends: a conversation held too long is the safe side.
    stranded: Vec<crate::broker::host_claims::HostClaim>,
    /// The launches that hold an instance's identifier and have not finished, by their token.
    ///
    /// A launch holds its identifier from its execution until its guard commits or gives it back,
    /// whatever ends the instance meanwhile, so no other path can take the identifier and no
    /// give-back can reach an instance another launch holds.
    launches: BTreeMap<ApplicationInstanceId, u64>,
    /// The token the next executed launch holds its instance by.
    next_launch: u64,
    arbitration: Arbitration,
    capabilities: CapabilityOwner,
    volatile: VolatileState,
    next_connection: u64,
    /// What carries an answer out on each live connection.
    ///
    /// An answer resolves a resource one connection created, and it goes back on that connection.
    /// Holding the transports by connection is what lets the admission choose the right one, so a
    /// mismatch is not something a writer discovers after the resource has been claimed.
    connection_dispatch:
        BTreeMap<GatewayConnectionId, std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>>,
    /// The declarative tables this host pinned at installation, by instance and package.
    ///
    /// Section 11: "Tables are pinned and qualified against the installed protocol version under
    /// the connector publisher's semantic trust grant." A table presented at connection time is
    /// compared with this, so a package cannot open a connection with a table nobody installed.
    pinned_tables: BTreeMap<(ApplicationInstanceId, PluginId), PinnedTable>,
    /// The installed package each connection identifier belongs to, for good.
    ///
    /// A declarative connection takes its pin's package when it opens, and a pin replaced while it
    /// is open changes nothing about it; a channel names its own package and is held here from
    /// the first request it records. An identifier keeps its package after its connection closes
    /// and across a restart, which reads it back from the ledger for every identifier that still
    /// holds an unresolved resource. Its requests are that package's, so no other package's
    /// binding interprets them and no answer to them goes out on a connection that reads another
    /// package's table.
    connection_packages: BTreeMap<GatewayConnectionId, PackageIdentity>,
    /// The newest moment at which a qualified connector's table routed an agent's own words for an
    /// instance of this session ([`BrokerState::words_route_of`]), if one ever did.
    ///
    /// It is the broker's memory alone: it is not written to the session's notices, a store or the
    /// wire. One broker serves one session. The end of an instance and the forgetting of its
    /// capabilities leave it where it is, so a session that was served stays served; the moment it
    /// holds says when, so a caller whose history begins later is not told of service from before.
    words_served_at: Option<TimestampMs>,
    /// How many frames of a qualified connector's route of the agent's own words gave no line, for
    /// each fixed reason ([`words::NoLine`]). It holds counts and no text.
    words_no_line: BTreeMap<words::NoLine, u64>,
    /// Every observer of this broker's transitions.
    ///
    /// One registry, the broker's own. A gateway asks for it rather than supplying one, so a
    /// second gateway's connections join the observers of the first instead of replacing them.
    watchers: crate::broker::duplex::Observatory,
    /// The last event announced about each live resource, so an event can name its parent.
    announced: BTreeMap<PendingResourceId, u64>,
    /// The position the next transition event takes in this broker's stream.
    ///
    /// It continues above whatever the ledger already holds, so one stream of transitions runs
    /// across restarts. A transition whose durable write fails leaves its number unused: the
    /// cursor orders what did happen and never claims to count it.
    next_event: u64,
    /// The generation of this broker stream instance, advanced on every restart.
    stream_generation: u64,
    /// The highest position this broker announced and could not record.
    ///
    /// A transition made while the journal is faulted is published and not written, so no replay
    /// can return it. Keeping the highest of those is what lets a recovery say that something
    /// after a consumer's cursor is gone, rather than handing back a shorter history and letting
    /// the consumer believe it is complete.
    unrecorded_after: u64,
    /// What the control daemon's admissions admit, as this worker read them: every binding made
    /// from admissions is made from this, under this lock.
    admitted: binder::Admitted,
    /// The bindings whose rows the store owes: a live binding's record a write could not bring to
    /// what it holds, and a forgotten binding's removal.
    owed_rows: std::collections::BTreeSet<BrokerBindingId>,
    /// The adapter notices still to be written to the session's journal, each with the stamp it
    /// was decided at.
    notices: Vec<binder::AdapterNotice>,
    /// The order clock a revocation and its clearance are stamped from, and the turns that end
    /// are, once the worker's service has handed it over. A broker that no service owns has none,
    /// and what it decides holds no stamp.
    order_clock: Option<crate::production::OrderClock>,
    /// Each package with a binding on one of its revoked releases, with those bindings.
    revoked: BTreeMap<PluginId, std::collections::BTreeSet<BrokerBindingId>>,
    /// Why each admitted package's declared actions were refused, by package hash.
    action_refusals: BTreeMap<Digest256, Vec<String>>,
    /// Where the plugin runtime has each binding's component, as its link last reported.
    component_states: BTreeMap<BrokerBindingId, (ComponentState, Option<String>)>,
    /// What a person is told about each binding's component beyond where it stands.
    component_notes: BTreeMap<BrokerBindingId, component::ComponentNotes>,
    /// The bindings whose component is failing: counted once as a failure of its adapter when it
    /// began to, and not again however often the runtime is asked and says no, until it runs.
    failing_components: std::collections::BTreeSet<BrokerBindingId>,
    /// How many plugin actions each binding admitted that nothing has sent or given up yet. The
    /// counter is shared with the permit of each such action, which counts itself out when it is
    /// dropped, so no lock is taken to do it.
    open_actions: BTreeMap<BrokerBindingId, Arc<std::sync::atomic::AtomicUsize>>,
    /// Woken when the set of bindings the plugin runtime is wanted for may have changed.
    component_changes: Arc<component::ComponentChanges>,
    /// Woken when what the session's application is doing may have changed: a transition of a
    /// pending resource, published whether or not the journal took it, and a turn that began,
    /// ended or was dropped with its binding.
    application_changes: Arc<tokio::sync::Notify>,
}

/// The tables one installation was qualified with, as the installation pinned them.
///
/// The tables themselves are held, not a description of them. A connection is interpreted with
/// what this host installed, so there is nothing for a package to present at connection time and
/// nothing to compare: altered framing, an altered classification or an added reverse operation
/// cannot reach the core, whatever labels travel beside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedTable {
    /// The qualified declarative table the core interprets this installation's frames with.
    pub table: kr_protocol::gateway::DeclarativeTable,
    /// The closed rich method table for its upstream version.
    pub rich: kr_protocol::gateway::RichMethodTable,
    /// The installed package the tables came from.
    ///
    /// A request a connection records with these tables is that package's request, and only that
    /// package's decoder gives it a meaning.
    pub package: PackageIdentity,
    /// What the core reads out of the stream these tables frame and how it answers an approval,
    /// where the installed connector's table says either.
    pub reading: Option<Arc<reading::Reading>>,
}

/// The trusted broker.
#[derive(Debug)]
pub struct Broker {
    state: Mutex<BrokerState>,
    /// Woken when an adapter notice may be waiting to be written to the session's journal.
    notices_ready: tokio::sync::Notify,
    /// The connection a recovery writes the gap through, held by one recovery at a time.
    ///
    /// While the fence is up nothing that holds the broker's lock touches the store: the store is
    /// what failed, and native arbitration waits on that lock. A recovery therefore writes what
    /// the gap holds through a connection of its own, off the lock, and takes the lock only to
    /// read the gap and to leave the fence. It is absent for a ledger held in memory, which has one
    /// connection and no file, so nothing can hold its write up; that ledger's recovery takes the
    /// lock for the write itself.
    recorder: Mutex<Option<Ledger>>,
    /// Where the session's description facts take what this broker decides: the thread an
    /// application selected, the events it reported, and the prompts it admitted.
    description_facts: std::sync::OnceLock<crate::description_facts::DescriptionFacts>,
    /// Where an agent turn that ended is queued for the session's journal, the attention store's
    /// record of it.
    session_notices: std::sync::OnceLock<Arc<crate::notices::SessionNotices>>,
    /// How a component is asked to prepare an action: the plugin runtime's client, once the link
    /// has one, and the bound on how many preparations are under way.
    component_calls: Arc<prepare::ComponentCalls>,
    /// What the worker has to offer the components of its bindings to observe, and what each has
    /// missed.
    observation: Arc<observation::ObservationLane>,
    /// The requests waiting for a component to decode them.
    decoding: Arc<decoding::DecodeQueue>,
    /// What this worker asks the control daemon about drafts.
    drafts: Arc<crate::daemon_link::Drafts>,
    /// The jobs, in all the helpers of this worker together, that may be unfinished. The creation of
    /// the application server draws on them, and that is a start Unix makes through a helper.
    #[cfg(unix)]
    rooms: crate::helper::Rooms,
    /// How many times each bundled adapter has failed to answer, and how: the failures the host
    /// reports about itself.
    adapter_failures: kr_protocol::metrics::Recorder,
    /// Where the next recovery stops before it writes the gap, for this host's own tests.
    #[cfg(feature = "testing")]
    recovery_pause: Mutex<Option<RecoveryPause>>,
    /// Where the next answer a channel writes stops before it is written, for this host's own
    /// tests.
    #[cfg(feature = "testing")]
    channel_write_pause: Mutex<Option<channels::WritePause>>,
    /// Where the next approval's answer stops before its dispatch marker is written, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    marker_pause: Mutex<Option<channels::WritePause>>,
    /// Where this host's own tests stop the transport's call that takes an operation, on the thread
    /// that makes it, before the broker's checks are asked once more. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    submit_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Where this host's own tests stop an approval's answer between its permit's last check and
    /// its dispatch marker's commit. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    commit_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// The instant this host's own tests hold the deadline clock at, where one is held. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    held_clock: Mutex<Option<TimestampMs>>,
    /// Where this host's own tests stop the transport's call that takes an operation, on the thread
    /// that makes it, after a channel's queue has taken the operation and before the call returns.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    queued_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Where this host's own tests stop the next frame of the words' route after it was decoded and
    /// before it is written. It carries no frame and no word: two channels of `()`. Compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    words_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

/// The two ends of one armed pause: what says the recovery arrived, and what lets it go on.
#[cfg(feature = "testing")]
type RecoveryPause = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// How many times one recovery writes the gap before it leaves the rest to the next attempt.
///
/// Native work goes on while the gap is written, and what it does belongs in the gap too, so a
/// recovery that finds the gap changed writes it again. Traffic that changes it on every pass
/// leaves the fence up until a later attempt finds a quiet enough moment.
const RECOVERY_PASSES: usize = 8;

impl Broker {
    /// Opens a broker whose durable records live beside the worker's receipt journal.
    ///
    /// `health` is the session's journal condition, and it is the broker's fence. The broker
    /// reports its own store's failures there, where they happen, and applies it before every
    /// decision it takes, so a receipt journal that stops answering fences rich work here and a
    /// ledger that stops answering fences it on the receipt path: one condition, one fence.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::StoreFault`] when the ledger's store cannot be opened or read, and
    /// [`BrokerError::LedgerUnavailable`] when what it holds cannot be read back.
    pub fn open(
        journal_path: Option<&std::path::Path>,
        session_id: SessionId,
        health: std::sync::Arc<crate::persistence::fault::JournalHealth>,
    ) -> Result<Self> {
        let ledger = Ledger::open(journal_path, std::sync::Arc::clone(&health))?;
        let recorder = journal_path
            .map(|path| Ledger::open(Some(path), std::sync::Arc::clone(&health)))
            .transpose()?;
        Self::from_ledgers(session_id, health, ledger, recorder)
    }

    pub(crate) fn from_ledgers(
        session_id: SessionId,
        health: std::sync::Arc<crate::persistence::fault::JournalHealth>,
        ledger: Ledger,
        recorder: Option<Ledger>,
    ) -> Result<Self> {
        // Live authority ends with the process that held it.
        ledger.remove_bindings_left()?;
        // A fault that opened and recovered before this broker existed is nothing it carried work
        // through; one still open is applied by the condition itself.
        let faults_applied = health.faults_opened();
        let mut arbitration = Arbitration::new();
        // A restarted worker starts from what it wrote, not from nothing. The dispatch marker is
        // read back with each resource: one that was answered comes back with its admission
        // spent, so nothing answers it again and a reconciliation settles it uncertain, and one
        // that was not comes back pending.
        for record in ledger.unresolved()? {
            arbitration.restore(record.resource, record.dispatched, record.decoder);
        }
        let mut profiles = ProfileStore::new();
        profiles.restore(ledger.profiles()?);
        // A recovery this host began and did not finish comes back as a recovery: it owes the
        // connection of every unresolved resource, and none of those is open in this process, so
        // its first pass settles them. Starting normal would make a resource this host may already
        // have answered claimable again.
        let mut volatile = VolatileState::new();
        if let Some((row, gap)) = ledger.unfinished_recovery()? {
            let owed: Vec<(ApplicationInstanceId, GatewayConnectionId)> = arbitration
                .iter()
                .filter(|pending| !pending.resource.state.is_terminal())
                .map(|pending| {
                    (
                        pending.resource.application_instance_id,
                        pending.resource.request.connection,
                    )
                })
                .collect();
            volatile.restore_recovering(row, gap, owed);
        }
        // And connection identifiers are numbered above everything this ledger has seen, so a new
        // connection never lands in an old one's namespace.
        let next_connection = ledger.highest_connection()?;
        // And transition events are numbered above everything this ledger has recorded, so the
        // stream a consumer follows has one order across a restart. What each live resource was
        // last announced under comes back with it, so the next event about one this host was
        // already answering names that event as its parent rather than starting a second chain.
        let next_event = ledger.highest_event()?.saturating_add(1);
        // The requests waiting for a component to decode them, which a change to the bindings wakes.
        let decoding = Arc::new(decoding::DecodeQueue::default());
        // One generation per open. Sequence numbers are unique inside a generation and mean
        // nothing across two, because a stretch the journal could not take spends numbers that the
        // next process hands out again.
        let stream_generation = ledger.advance_stream_generation()?;
        let announced: BTreeMap<PendingResourceId, u64> =
            ledger.latest_events()?.into_iter().collect();
        // And each identifier that still holds an unresolved resource keeps the package it
        // recorded its requests under, so a restart reads them as that package's as the process
        // before it did.
        let connection_packages: BTreeMap<GatewayConnectionId, PackageIdentity> =
            ledger.connection_packages()?.into_iter().collect();
        Ok(Self {
            state: Mutex::new(BrokerState {
                session_id,
                health,
                faults_applied,
                ledger,
                gateway: Gateway::new(),
                instances: BTreeMap::new(),
                bindings: BTreeMap::new(),
                tokens: TokenStore::new(),
                profiles,
                retiring: Vec::new(),
                stranded: Vec::new(),
                launches: BTreeMap::new(),
                next_launch: 1,
                arbitration,
                capabilities: CapabilityOwner::new(),
                volatile,
                next_connection,
                connection_dispatch: BTreeMap::new(),
                pinned_tables: BTreeMap::new(),
                connection_packages,
                words_served_at: None,
                words_no_line: BTreeMap::new(),
                watchers: crate::broker::duplex::Observatory::new(),
                announced,
                next_event,
                stream_generation,
                unrecorded_after: 0,
                admitted: binder::Admitted::default(),
                owed_rows: std::collections::BTreeSet::new(),
                notices: Vec::new(),
                order_clock: None,
                revoked: BTreeMap::new(),
                action_refusals: BTreeMap::new(),
                component_states: BTreeMap::new(),
                component_notes: BTreeMap::new(),
                failing_components: std::collections::BTreeSet::new(),
                open_actions: BTreeMap::new(),
                component_changes: Arc::new(component::ComponentChanges::new(Arc::clone(
                    &decoding,
                ))),
                application_changes: Arc::new(tokio::sync::Notify::new()),
            }),
            notices_ready: tokio::sync::Notify::new(),
            recorder: Mutex::new(recorder),
            description_facts: std::sync::OnceLock::new(),
            session_notices: std::sync::OnceLock::new(),
            component_calls: Arc::new(prepare::ComponentCalls::new()),
            observation: Arc::new(observation::ObservationLane::new()),
            decoding,
            drafts: Arc::new(crate::daemon_link::Drafts::new()),
            #[cfg(unix)]
            rooms: crate::helper::Rooms::new(crate::helper::HELPER_ROOM),
            adapter_failures: kr_protocol::metrics::Recorder::new(
                kr_ipc::install::measured_environment(),
            ),
            #[cfg(feature = "testing")]
            recovery_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            channel_write_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            marker_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            submit_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            commit_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            held_clock: Mutex::new(None),
            #[cfg(feature = "testing")]
            queued_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            words_pause: Mutex::new(None),
        })
    }

    /// The count of unfinished jobs that every helper of this worker draws on: one count for the
    /// worker, made once when the broker is opened.
    #[cfg(unix)]
    pub(crate) fn rooms(&self) -> &crate::helper::Rooms {
        &self.rooms
    }

    /// Wakes `changes` after every transition event this broker commits from now on, on both of
    /// its connections to the ledger, so that whoever follows the session's approvals reads the
    /// new transition without waiting for a timer.
    pub fn attach_attention_changes(&self, changes: Arc<tokio::sync::Notify>) {
        self.state().ledger.attach_changes(Arc::clone(&changes));
        if let Some(recorder) = self
            .recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            recorder.attach_changes(changes);
        }
    }

    /// Hands the broker the session's description facts, once: what it decides from then on is
    /// recorded there as well.
    pub fn set_description_facts(&self, facts: crate::description_facts::DescriptionFacts) {
        let _ = self.description_facts.set(facts);
    }

    /// Hands the broker the queue of the session's own work that its journal is to take, once: a
    /// turn that ends is queued there.
    pub fn set_session_notices(&self, notices: Arc<crate::notices::SessionNotices>) {
        let _ = self.session_notices.set(notices);
    }

    /// Hands the broker the order clock the notices it decides are stamped from, once: a second
    /// call changes nothing.
    pub fn set_order_clock(&self, clock: crate::production::OrderClock) {
        self.state().order_clock.get_or_insert(clock);
    }

    /// Holds the broker's state lock, as a commit to a store that has stopped does while it waits,
    /// until the returned end lets it go, for this host's own tests. Every call that needs the
    /// broker's state waits meanwhile.
    ///
    /// Returns the end that says the lock is held and the end that lets it go; dropping the second
    /// lets it go too. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_the_state(
        self: &Arc<Self>,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let broker = Arc::clone(self);
        let (held, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let guard = broker.state();
            let _ = held.send(());
            let _ = go.recv();
            drop(guard);
        });
        (watch, release)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BrokerState> {
        // A poisoned lock means a caller panicked mid-decision. Every write here is planned
        // against the state, written to the ledger and only then applied, so what a panic leaves
        // behind is the state as it was rather than half a transition, and continuing is what
        // lets a cleanup that runs while unwinding still settle what it holds.
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The journal condition is applied before anything is decided under this lock, which is
        // what makes the fence one serial fence: no decision here can be taken on the far side of
        // a fault the receipt path has already seen.
        state.follow_health(kr_ipc::now_ms());
        state
    }

    // -- instances ----------------------------------------------------------------------------

    /// Registers one application instance no launch of this broker made.
    ///
    /// Its history starts empty and numbers its entries from one: an instance's identifier is its
    /// own for good, so no cursor of another life of the host can be read as one of this
    /// instance's.
    ///
    /// An identifier another path holds is refused: one already registered, and one a launch holds
    /// or an adoption has recorded. A launch registers its own instance through
    /// [`LaunchReservation::register`], with the reservation that proves the identifier is its own.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the identifier is already held.
    pub fn register_instance(
        &self,
        application_instance_id: ApplicationInstanceId,
        mode: IntegrationMode,
        profile_id: Option<LaunchProfileId>,
        process: Option<ManagedProcess>,
    ) -> Result<()> {
        let semantic = crate::broker::semantic::SemanticLog::new(Arc::clone(&self.observation));
        let mut state = self.state();
        state.check_unheld(application_instance_id)?;
        state.insert_instance(application_instance_id, mode, profile_id, process, semantic);
        Ok(())
    }

    /// Registers the instance one executed launch reserved, for [`LaunchReservation::register`].
    ///
    /// The launch's token must still hold the identifier, and nothing may be registered under it:
    /// both hold for as long as the reservation exists, so this refuses only a registration no
    /// reservation could make.
    pub(crate) fn register_reserved(
        &self,
        application_instance_id: ApplicationInstanceId,
        token: u64,
        mode: IntegrationMode,
        profile_id: Option<LaunchProfileId>,
        process: Option<ManagedProcess>,
    ) -> Result<()> {
        let semantic = crate::broker::semantic::SemanticLog::new(Arc::clone(&self.observation));
        let mut state = self.state();
        if state.launches.get(&application_instance_id) != Some(&token) {
            return Err(BrokerError::invalid(format!(
                "{application_instance_id} is not held by this launch"
            )));
        }
        if state.instances.contains_key(&application_instance_id) {
            return Err(BrokerError::invalid(format!(
                "{application_instance_id} is already registered, and a launch registers only the \
                 instance it reserved"
            )));
        }
        state.insert_instance(application_instance_id, mode, profile_id, process, semantic);
        Ok(())
    }

    /// Lets go of one launch's hold on its identifier, because the launch has committed.
    ///
    /// From here the instance is an ordinary instance: it ends when it ends, and its identifier is
    /// free once it has.
    pub(crate) fn commit_launch(&self, application_instance_id: ApplicationInstanceId, token: u64) {
        let mut state = self.state();
        if state.launches.get(&application_instance_id) == Some(&token) {
            state.launches.remove(&application_instance_id);
        }
    }

    /// Records an application instance the host detected rather than started, with the profile it
    /// was observed running and the process it was found running as, as one operation.
    ///
    /// Section 12: manual launches remain valid and trigger the same detection and capability
    /// process, and detection never creates a gateway after the fact, so the instance has no
    /// process record and the mode is the one observed. The process it was found running as places
    /// the questions it asks and nothing more ([`Instance::observed`]). An identifier another path
    /// holds is refused, and the profile is written before either is kept, so a refused or failed
    /// adoption leaves nothing behind.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the identifier is already held or a live
    /// instance holds a profile of the same identifier, and [`BrokerError::LedgerUnavailable`]
    /// when the profile cannot be recorded.
    pub fn adopt_instance(
        &self,
        profile: LaunchProfile,
        application_instance_id: ApplicationInstanceId,
        process: ProcessStartIdentity,
        saved_conversation: Option<String>,
    ) -> Result<()> {
        let semantic = crate::broker::semantic::SemanticLog::new(Arc::clone(&self.observation));
        let mut state = self.state();
        state.check_unheld(application_instance_id)?;
        state.profiles.check_profile_unheld(&profile.profile_id)?;
        state.stored(kr_ipc::now_ms(), "a launch profile", |ledger| {
            ledger.put_profile(&profile, Some(application_instance_id))
        })?;
        let mode = profile.mode;
        let profile_id = profile.profile_id.clone();
        state
            .profiles
            .adopt(profile, application_instance_id, saved_conversation);
        state.insert_instance(
            application_instance_id,
            mode,
            Some(profile_id),
            None,
            semantic,
        );
        #[cfg(feature = "testing")]
        crate::plugin_link_trace::adopted(application_instance_id, &process);
        if let Some(instance) = state.instances.get_mut(&application_instance_id) {
            instance.observed = Some(process);
        }
        Ok(())
    }

    /// Returns one instance's binding state.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn binding_state(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<AgentBindingState> {
        self.state()
            .binding_state_with_fence(application_instance_id)
    }

    /// Advances the binding revision, because the upstream owner or selected thread changed.
    ///
    /// Everything prepared against the old revision stops being authority at this moment: the
    /// tokens are withdrawn, the source generation moves on so an older frame cannot become a
    /// resource, the evidence gathered through the old binding is invalidated, and the
    /// conversation this instance owns moves with it, so the conversation it left is free and the
    /// one it took is not.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance, and
    /// [`BrokerError::Launch`] when another live execution already owns the conversation being
    /// selected.
    pub fn advance_binding(
        &self,
        application_instance_id: ApplicationInstanceId,
        thread_id: Option<AgentThreadId>,
        now: TimestampMs,
    ) -> Result<AgentBindingRevision> {
        self.state()
            .advance_binding(application_instance_id, thread_id, now)
    }

    /// Withdraws what this broker holds about an instance whose program the host cannot confirm
    /// still runs the code it checked, and holds the instance so that nothing is recorded for it
    /// again.
    ///
    /// The image check refuses a program that is not the one that was hashed, and also one whose
    /// image could not be read or kept changing while it was read, so `why` is the check's own
    /// account. Every record that names the binary and is not already `NotTested`, usable or not,
    /// is made `NotTested` with a reason that carries it, cut to [`MAX_BROKER_REASON_LEN`]; a
    /// record that was already `NotTested` keeps its earlier reason. The permit's final check
    /// refuses a held instance, so a mutation admitted before the refusal is not sent after it. No
    /// token is withdrawn and no binding revision moves.
    ///
    /// The check runs at the next authenticated bridge of the instance and at a gateway's one
    /// accept, not at the exec itself, and an exec that keeps a gateway's socket open and makes no
    /// later bridge is not seen. One that closes the socket ends the connection and so the
    /// transport its mutations used; the application instance ends when its process does. A
    /// gateway's server image is checked once, when the server starts, and an exec of the server
    /// is not seen either. An instance that is not registered is left alone: a refusal that
    /// arrives after the end must not set a hold that nothing will clear.
    pub fn image_refused(&self, application_instance_id: ApplicationInstanceId, why: &str) {
        let mut state = self.state();
        if !state.instances.contains_key(&application_instance_id) {
            return;
        }
        let mut reason = format!(
            "the host cannot confirm that the program still runs the code it checked: {why}"
        );
        reason.truncate(reason.floor_char_boundary(MAX_BROKER_REASON_LEN));
        state.capabilities.invalidate_instance(
            application_instance_id,
            InstanceInvalidation::BinaryChanged,
            &reason,
            kr_ipc::now_ms(),
        );
    }

    /// Records the turn the upstream says is running.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn set_turn(
        &self,
        application_instance_id: ApplicationInstanceId,
        turn_id: Option<AgentTurnId>,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.turn_id = turn_id;
        // What a component is told about its bound execution may have changed.
        state.component_changes.notify_one();
        state.application_changed();
        Ok(())
    }

    /// Returns what wakes whoever follows what this session's application is doing.
    ///
    /// It is woken after every transition of a pending resource this broker publishes, after the
    /// journal took it or not, and whenever an instance's running turn begins, ends or is dropped
    /// because its binding moved or the instance ended. A wake says that [`Broker::application`]
    /// may answer differently, not that it does.
    #[must_use]
    pub fn application_changes(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.state().application_changes)
    }

    /// Returns what the broker holds that says what the session's application is doing at `now`:
    /// whether a request is waiting for a decision, and whether an instance is running a turn.
    ///
    /// A request counts only once it is an approval, which is when the connector's table answers
    /// its method and a binding that holds the decoding grant has interpreted it; a reverse request
    /// that nothing interpreted is no approval. It counts while somebody can still answer it: from
    /// the moment it is waiting until its resource reaches a state nothing follows, or until the
    /// deadline the upstream put on it, since an answer is refused from that moment and the
    /// request is no longer one a person is on the way to. An answer already in flight is counted
    /// whatever the deadline says, because the claim decides what became of it and not the clock.
    /// The facts name the earliest deadline still ahead, which is when to look again.
    #[must_use]
    pub fn application(&self, now: TimestampMs) -> ApplicationFacts {
        let state = self.state();
        let mut approval_pending = false;
        let mut next_deadline: Option<TimestampMs> = None;
        for pending in state.arbitration.iter() {
            if pending.resource.kind != kr_protocol::gateway::PendingKind::Approval {
                continue;
            }
            match pending.resource.state {
                PendingState::Claimed => approval_pending = true,
                PendingState::Pending => match pending.resource.deadline_ms.as_ref() {
                    None => approval_pending = true,
                    Some(deadline) if deadline.get() > now.get() => {
                        approval_pending = true;
                        next_deadline = Some(next_deadline.map_or(*deadline, |earliest| {
                            TimestampMs::new(earliest.get().min(deadline.get()))
                        }));
                    }
                    Some(_) => {}
                },
                PendingState::Resolved
                | PendingState::Cancelled
                | PendingState::Expired
                | PendingState::Uncertain => {}
            }
        }
        ApplicationFacts {
            approval_pending,
            next_deadline,
            turn_running: state
                .instances
                .values()
                .any(|instance| instance.turn_id.is_some()),
        }
    }

    /// Returns whether the broker holds an approval that may still be open at the agent: one that
    /// is pending whatever its deadline, one that an answer has claimed, and one whose answer went
    /// and whose outcome is not known.
    ///
    /// This is wider than [`Broker::application`], which stops counting a request once the
    /// deadline the upstream put on it has passed, and does not count an uncertain one. The
    /// agent that asked can still be waiting at its terminal for either, so a paste that must not
    /// land in the answer of a request counts both. A resource is held here for as long as its
    /// connection is open, which is as long as the agent can be waiting on it: once the connection
    /// has gone the live map forgets the resource, and nothing is left at the agent to answer.
    #[must_use]
    pub fn approval_open(&self) -> bool {
        self.state().arbitration.iter().any(|pending| {
            pending.resource.kind == kr_protocol::gateway::PendingKind::Approval
                && matches!(
                    pending.resource.state,
                    PendingState::Pending | PendingState::Claimed | PendingState::Uncertain
                )
        })
    }

    /// Suspends rich mutations until the binding can be verified.
    ///
    /// The terminal stays available throughout. This is the state section 12 requires when a
    /// native selection cannot be observed reliably, and it is a state rather than an error
    /// because the session is still perfectly usable.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn suspend_rich_mutations(
        &self,
        application_instance_id: ApplicationInstanceId,
        reason: impl Into<String>,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.rich_suspension = Some(reason.into());
        Ok(())
    }

    /// Suspends an instance's rich mutations because nothing reads which conversation its
    /// gateway-served terminal has selected ([`THREAD_NOT_READ`]).
    ///
    /// The terminal stays available. [`Broker::resume_rich_mutations`] does not lift this: a reply
    /// from the server that names the conversation does, and so is the only thing that does.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn withhold_thread(&self, application_instance_id: ApplicationInstanceId) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.thread_unread = Some(THREAD_NOT_READ);
        Ok(())
    }

    /// Lifts the suspension, because the binding has been verified.
    ///
    /// A native bridge's own suspension, while it cannot vouch for the application's thread, is not
    /// this one: it is lifted only by the bridge's next report the host can order. Nor is the
    /// unread thread of a gateway-served terminal, nor a wait on a selection the terminal asked
    /// for.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn resume_rich_mutations(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.rich_suspension = None;
        Ok(())
    }

    /// Binds what carries prepared operations to one instance's upstream.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn bind_dispatch(
        &self,
        application_instance_id: ApplicationInstanceId,
        dispatch: std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.dispatch = Some(dispatch);
        Ok(())
    }

    /// Registers what carries answers out on one live connection.
    ///
    /// A resource is created by a connection and answered on it. This is what the admission looks
    /// the transport up in, so the answer's transport is chosen from the resource rather than from
    /// the instance, which may have several connections open.
    pub fn bind_connection_dispatch(
        &self,
        connection: GatewayConnectionId,
        dispatch: std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>,
    ) {
        self.state()
            .connection_dispatch
            .insert(connection, dispatch);
    }

    /// Takes back the transport one instance's rich mutations were going out over.
    ///
    /// A connection that has ended is not a route to the upstream any more, and an instance left
    /// pointing at one would admit a mutation against a transport nothing is reading. Only the
    /// transport that is still bound is withdrawn, so a connection that replaced this one keeps
    /// its own.
    pub fn unbind_dispatch(
        &self,
        application_instance_id: ApplicationInstanceId,
        dispatch: &std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>,
    ) {
        let mut state = self.state();
        let Some(instance) = state.instances.get_mut(&application_instance_id) else {
            return;
        };
        if instance
            .dispatch
            .as_ref()
            .is_some_and(|held| std::sync::Arc::ptr_eq(held, dispatch))
        {
            instance.dispatch = None;
        }
    }

    /// Returns what carries answers out on one connection, where anything does.
    #[must_use]
    pub fn connection_dispatch(
        &self,
        connection: GatewayConnectionId,
    ) -> Option<std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>> {
        self.state().connection_dispatch.get(&connection).cloned()
    }

    /// Returns whether an instance of this broker names `process` as its own, by its whole
    /// identity.
    ///
    /// A launch registers its instance with the process that presented itself, and that process
    /// keeps its identity when it execs the program, so a program the integration launched is held
    /// here from its admission on. Adoption asks this before it records anything.
    #[must_use]
    pub fn holds_process(&self, process: &ProcessStartIdentity) -> bool {
        self.state().instances.values().any(|instance| {
            instance
                .process
                .as_ref()
                .is_some_and(|held| held.process.matches(process))
                || instance
                    .backend
                    .as_ref()
                    .is_some_and(|server| server.matches(process))
        })
    }

    /// Records the application server this host started for one instance, so that what the server
    /// starts is placed under the instance.
    ///
    /// # Errors
    ///
    /// Returns the refusal for an identifier no instance has.
    pub fn set_instance_backend(
        &self,
        application_instance_id: ApplicationInstanceId,
        server: ProcessStartIdentity,
    ) -> Result<()> {
        let mut state = self.state();
        let Some(instance) = state.instances.get_mut(&application_instance_id) else {
            // The instance ended while its server was being started. Its claims wait for the
            // server named from here, which the caller retires.
            for waiting in &mut state.retiring {
                if waiting.is(application_instance_id, None) {
                    waiting.server = Some(server.clone());
                }
            }
            return Err(unknown_instance(application_instance_id));
        };
        instance.backend = Some(server);
        instance.server_starting = false;
        instance.server_retired = None;
        Ok(())
    }

    /// Ends an instance: its native terminal application is gone, whichever way it went (it exited
    /// on purpose, its session closed, it never connected to its backend, or it could not be
    /// adopted).
    ///
    /// Section 7 draws the line here and it is the line users notice: quitting the agent ends the
    /// agent, and closing the window you were watching it through does not. The second half is the
    /// session's attachments, which are the worker session's own table and which this broker
    /// never sees, so nothing here can end an instance because one was closed.
    ///
    /// Returns true when an instance was registered under `application_instance_id` and its
    /// record was removed.
    pub fn end(&self, application_instance_id: ApplicationInstanceId) -> bool {
        let ended = self.state().end_instance(application_instance_id);
        if ended {
            self.notices_ready.notify_one();
        }
        ended
    }

    /// Gives back everything one launch took, because it failed before it was committed.
    ///
    /// An executed launch has reserved its conversation and named its instance, and it may have
    /// registered that instance, before the process it started can be used. A launch that fails
    /// after that point gives all of it back, so a retry is not refused for a launch that never
    /// happened and nothing is left describing a process that was stopped. Only the guards a launch
    /// holds call this, [`LaunchReservation`] and [`RegisteredLaunch`], with their token, and it
    /// gives back only while that token still holds the identifier: no other path can register or
    /// adopt an identifier a launch holds, so what is given back is the launch's own.
    pub(crate) fn give_back_launch(
        &self,
        application_instance_id: ApplicationInstanceId,
        token: u64,
    ) {
        let mut state = self.state();
        if state.launches.get(&application_instance_id) != Some(&token) {
            return;
        }
        state.launches.remove(&application_instance_id);
        let removed = state.instances.remove(&application_instance_id);
        #[cfg(feature = "testing")]
        crate::plugin_link_trace::instance_ended(application_instance_id);
        let server = removed.as_ref().map_or(ServerOf::None, ServerOf::of);
        if let Some(agent) = removed.and_then(|instance| instance.process) {
            release_agent_job(&state.instances, &agent.process);
        }
        state.tokens.withdraw(application_instance_id);
        let claims = state.profiles.release(application_instance_id);
        state.hold_until_retired(application_instance_id, server, claims);
        state.capabilities.forget(application_instance_id);
        // An instance given back must not stay bound: its bindings go from memory at once, and
        // their rows now or, where the store refuses, as soon as it takes writes again.
        state.forget_instance(application_instance_id, kr_ipc::now_ms());
        drop(state);
        self.notices_ready.notify_one();
    }

    // -- bindings, grants and decoding trust --------------------------------------------------

    /// Binds one component to one instance, with the grants and trust a test's own descriptor
    /// gives it, for this host's own tests: a shipped build binds only what the admissions it holds
    /// admit ([`Broker::bind`]).
    ///
    /// A binding identifier names one package for as long as it is bound: what its decoder
    /// interpreted carries that package's meaning. The same package may bind it again, which
    /// replaces its grants and trust and drops its actions and its fault state.
    ///
    /// The rule that an instance has one binding is [`Broker::bind`]'s, for the bindings a shipped
    /// build makes; a test's own descriptor may be bound to an instance beside another binding.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Trust`] when a trust record breaks a rule,
    /// [`BrokerError::PermissionDenied`] when the trust was granted to a different package or the
    /// grant it depends on is absent, [`BrokerError::InvalidArgument`] when the identifier is
    /// bound to another package, and [`BrokerError::LedgerUnavailable`] when the record cannot be
    /// written.
    #[cfg(feature = "testing")]
    #[allow(clippy::too_many_arguments)]
    pub fn bind_descriptor(
        &self,
        binding_id: BrokerBindingId,
        application_instance_id: ApplicationInstanceId,
        plugin_id: PluginId,
        publisher_id: PublisherId,
        package_digest: Digest256,
        grants: BrokerGrants,
        trust: Option<DecodingTrust>,
        now: TimestampMs,
    ) -> Result<()> {
        if let Some(trust) = trust.as_ref() {
            trust.validate()?;
            // Trust without the grant it depends on is a record that would never be acted on.
            // Refusing it here is what keeps "explicit" from meaning "written down somewhere".
            if !grants.holds(BrokerGrant::ApprovalInterpreter) {
                return Err(BrokerError::denied(
                    "decoding trust needs the approval interpreter grant",
                ));
            }
            // And trust granted to one package is never another's. Without this check the ledger
            // would record the bound package's identity beside an interpretation the trust was
            // never granted for, which is the mismatch the ledger exists to make visible.
            if !trust.belongs_to(&plugin_id, &publisher_id, &package_digest) {
                return Err(BrokerError::denied(format!(
                    "this decoding trust was granted to {} at another digest, not to {plugin_id}",
                    trust.plugin_id
                )));
            }
        }
        let mut state = self.state();
        let package = PackageIdentity {
            plugin_id: plugin_id.clone(),
            publisher_id: publisher_id.clone(),
            package_digest,
        };
        if let Some(bound) = state.bindings.get(&binding_id)
            && bound.package() != package
        {
            return Err(BrokerError::invalid(format!(
                "binding {binding_id} runs {}, and an identifier names one package for as long as \
                 it is bound, so {} does not take it",
                bound.package().name(),
                package.beside(&bound.package())
            )));
        }
        let binding = Binding {
            binding_id,
            application_instance_id,
            plugin_id,
            publisher_id,
            package_digest,
            grants,
            streams: binder::Streams::default(),
            trust,
            actions: BTreeMap::new(),
            rich_disabled: None,
            release: None,
            repository_generation: None,
            ending: false,
            frame: None,
            executable: None,
            connector: None,
            connector_digest: None,
            revocation_disabled: false,
            revoked: false,
            component: None,
            attachments: None,
        };
        let record = binding.record(now);
        state.stored(now, "binding a component", |ledger| {
            ledger.put_binding(&record)
        })?;
        state.bindings.insert(binding_id, binding);
        state.renew_every_gateway_evidence(now);
        Ok(())
    }

    /// Forgets one binding, for this host's own tests that bind a package to an instance a test's
    /// own descriptor is bound to, since an instance has one binding. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    pub fn forget_binding(&self, binding_id: BrokerBindingId) {
        self.state().forget(vec![binding_id], kr_ipc::now_ms());
    }

    /// Returns every live binding with the release it holds, for a report on plugin admissions.
    ///
    /// Only a binding made from admissions knows its release; one made from a test's own
    /// descriptor is not a release this host's catalogue installed, and is not reported.
    #[must_use]
    pub fn live_bindings(&self) -> Vec<kr_protocol::admission::LiveBinding> {
        let state = self.state();
        state
            .bindings
            .values()
            .filter_map(|binding| {
                binding.release.as_ref().map(|release| {
                    let component = component::report_of(
                        binding,
                        state.component_states.get(&binding.binding_id),
                        state.component_notes.get(&binding.binding_id),
                        self.observation.is_private(),
                    );
                    #[cfg(feature = "testing")]
                    let component = crate::plugin_link_trace::with_tail(component);
                    kr_protocol::admission::LiveBinding {
                        binding_id: binding.binding_id,
                        application_instance_id: binding.application_instance_id,
                        release: release.clone(),
                        ending: binding.ending,
                        component: Nullable(component),
                    }
                })
            })
            .collect()
    }

    /// Returns the grants one binding holds.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn grants(&self, binding_id: BrokerBindingId) -> Result<BrokerGrants> {
        self.state()
            .bindings
            .get(&binding_id)
            .map(|binding| binding.grants.clone())
            .ok_or_else(|| unknown_binding(binding_id))
    }

    /// Withdraws one grant from one binding, leaving the others exactly as they were.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding, and
    /// [`BrokerError::LedgerUnavailable`] when the change cannot be written.
    pub fn withdraw_grant(&self, binding_id: BrokerBindingId, grant: BrokerGrant) -> Result<()> {
        let mut state = self.state();
        let binding = state
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        let mut grants = binding.grants.clone();
        grants.remove(grant);
        // Withdrawing the interpreter grant withdraws what depended on it. Leaving the trust
        // record behind would leave a record the broker would refuse to act on anyway, and a
        // record nobody acts on is one somebody will eventually read as permission.
        let trust = if grant == BrokerGrant::ApprovalInterpreter {
            None
        } else {
            binding.trust.clone()
        };
        let record = BindingRecord {
            grants: grants.clone(),
            trust: trust.clone(),
            ..binding.record(TimestampMs::new(0))
        };
        state.stored(kr_ipc::now_ms(), "changing a grant", |ledger| {
            ledger.put_binding(&record)
        })?;
        let binding = state
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        binding.grants = grants;
        binding.trust = trust;
        // Observation withdrawn is every stream withdrawn with it.
        if grant == BrokerGrant::Observation {
            binding.streams = binder::Streams::default();
            state.component_changes.notify_one();
        }
        state.renew_every_gateway_evidence(kr_ipc::now_ms());
        Ok(())
    }

    /// Withdraws one binding's right to answer what it decodes, leaving its decoding in place.
    ///
    /// The installation's grants narrow when `approval.respond` leaves them: the binding's trust
    /// no longer encodes a response, the change is written, and every answer path meets the
    /// recheck at the claim that refuses a decoder which may no longer encode. What it already
    /// interpreted stays interpreted and visible.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding, and
    /// [`BrokerError::LedgerUnavailable`] when the change cannot be written.
    pub fn withdraw_answering(&self, binding_id: BrokerBindingId) -> Result<()> {
        let mut state = self.state();
        let binding = state
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        let trust = binding.trust.clone().map(|trust| DecodingTrust {
            may_encode_response: false,
            ..trust
        });
        let record = BindingRecord {
            trust: trust.clone(),
            ..binding.record(TimestampMs::new(0))
        };
        state.stored(kr_ipc::now_ms(), "withdrawing an answer right", |ledger| {
            ledger.put_binding(&record)
        })?;
        let binding = state
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        binding.trust = trust;
        state.renew_every_gateway_evidence(kr_ipc::now_ms());
        Ok(())
    }

    /// Records that a component fault has disabled one binding's rich capabilities.
    ///
    /// Native traffic is untouched: nothing in this function reaches the forwarding path. The
    /// disabling is the fault's from here, whatever disabled the binding before: a revocation that
    /// stops standing, or a policy that only warns, lifts nothing a fault did.
    pub fn disable_rich(&self, binding_id: BrokerBindingId, reason: impl Into<String>) {
        let mut state = self.state();
        let Some(binding) = state.bindings.get_mut(&binding_id) else {
            return;
        };
        binding.rich_disabled = Some(reason.into());
        binding.revocation_disabled = false;
        let package = binding.plugin_id.clone();
        // A component that is stopped for good has failed, once, whether or not the runtime had
        // already said it was unavailable.
        let began_failing = state.failing_components.insert(binding_id);
        state.renew_every_gateway_evidence(kr_ipc::now_ms());
        let changes = Arc::clone(&state.component_changes);
        drop(state);
        changes.notify_one();
        if began_failing {
            self.component_failed(&package);
        }
    }

    /// Returns true when this instance has bindings and every one of them is rich-disabled.
    ///
    /// One disabled binding stops that binding's rich capabilities. All of them disabled stops
    /// the instance's, because there is nothing left to interpret or prepare with.
    #[must_use]
    pub fn rich_bindings_all_disabled(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> bool {
        let state = self.state();
        let mut bound = state
            .bindings
            .values()
            .filter(|binding| binding.application_instance_id == application_instance_id)
            .peekable();
        bound.peek().is_some() && bound.all(|binding| binding.rich_disabled.is_some())
    }

    /// Returns why one binding's rich capabilities are disabled, when they are.
    #[must_use]
    pub fn rich_disabled(&self, binding_id: BrokerBindingId) -> Option<String> {
        self.state()
            .bindings
            .get(&binding_id)
            .and_then(|binding| binding.rich_disabled.clone())
    }

    // -- source frames ------------------------------------------------------------------------

    /// Records one immutable frame of upstream bytes against an instance.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance, and
    /// [`BrokerError::InvalidArgument`] when the frame is too large.
    pub fn record_source(
        &self,
        application_instance_id: ApplicationInstanceId,
        bytes: &[u8],
        now: TimestampMs,
    ) -> Result<SourceEventHandle> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let handle = SourceEventHandle::new(format!("src-{}", kr_ipc::new_uuid()))
            .map_err(|error| BrokerError::invalid(format!("source handle: {error}")))?;
        let frame = SourceFrame::new(handle.clone(), instance.source_generation, bytes, now)?;
        // No connection recorded it, so no package's decoder may give it a meaning.
        instance.retain(frame, None);
        Ok(handle)
    }

    /// Returns one recorded source frame.
    #[must_use]
    pub fn source(
        &self,
        application_instance_id: ApplicationInstanceId,
        handle: &SourceEventHandle,
    ) -> Option<SourceFrame> {
        self.state()
            .instances
            .get(&application_instance_id)
            .and_then(|instance| instance.frames.get(handle))
            .map(|held| held.frame.clone())
    }

    // -- the decoder path ---------------------------------------------------------------------

    /// Records one opaque native request before it is forwarded, and forwards it.
    ///
    /// Section 11: "The broker records opaque native requests before forwarding them and
    /// arbitrates responses by their IDs." What is recorded is the request, not an approval: its
    /// interpretation is not verified, so no client may offer it as something a person answers.
    /// A request the table does not classify also suspends the instance's rich mutations, because
    /// nothing here knows what it did.
    ///
    /// A request the table names as a reverse operation is not forwarded: this host performs it,
    /// and [`Broker::receive_upstream`] records it with its one answer already admitted. It is
    /// refused here rather than recorded as an ordinary request, because a reverse request
    /// recorded without that admission is one the native client or a rich answer could claim.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when the connection is not a worker-launched
    /// native one, [`BrokerError::InvalidArgument`] when the frame is not one the table describes
    /// or names a reverse operation, and [`BrokerError::LedgerUnavailable`] when a durable record
    /// cannot be written.
    pub fn forward_native(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
    ) -> Result<(Forwarded, Option<PendingResource>)> {
        let privacy = self.observation.privacy_mark();
        let state = self.state();
        let forwarded = state.gateway.forward_native(connection, frame)?;
        if let Some(operation) = state.reverse_operation(connection, &forwarded.method) {
            return Err(BrokerError::invalid(format!(
                "{} asks this host to perform {operation}, and such a request is admitted with its \
                 one answer rather than forwarded",
                forwarded.method
            )));
        }
        let resource =
            self.record_and_offer_native(state, connection, &forwarded, frame, now, privacy)?;
        Ok((forwarded, resource))
    }

    /// Records one native request the table read, and offers it to the observation.
    ///
    /// These are the steps [`Broker::receive_upstream`] takes for a request it forwards, once it
    /// has told that request from one this host performs; [`Broker::forward_native`] takes them
    /// through the same function. The guard is taken by value: the request is recorded and its
    /// observation tap is built under the lock, and the guard is dropped before the offer, which
    /// runs without the lock.
    fn record_and_offer_native(
        &self,
        mut state: std::sync::MutexGuard<'_, BrokerState>,
        connection: GatewayConnectionId,
        forwarded: &Forwarded,
        frame: &[u8],
        now: TimestampMs,
        privacy: observation::PrivacyMark,
    ) -> Result<Option<PendingResource>> {
        let resource = state.record_native(
            connection,
            forwarded,
            frame,
            now,
            !self.observation.unchanged_since(privacy),
        )?;
        let tap = self
            .observation
            .wants_native()
            .then(|| {
                state.observation_tap(
                    connection,
                    forwarded,
                    resource.as_ref(),
                    &self.observation,
                    privacy,
                )
            })
            .flatten();
        drop(state);
        self.offer_upstream(tap, frame, now);
        Ok(resource)
    }

    /// Takes one request frame the upstream sent: records it and says where it goes.
    ///
    /// Most requests go to the native client, recorded first, exactly as
    /// [`Broker::forward_native`] records them. A request the connection's own pinned table names
    /// as a reverse operation is one this host performs itself, and three things happen to it under
    /// this one lock, in this order:
    ///
    /// 1. **It is recorded**, as every request with an identifier is.
    /// 2. **What to do about it is decided** from the request and the instance's granted host
    ///    directory alone. Nothing touches the filesystem here; a request the grant does not cover,
    ///    a name that leaves the directory or a write over its bound becomes a refusal.
    /// 3. **The one admission to answer it is taken, and the marker committed.** No native answer
    ///    and no rich answer can take it afterwards, so the host's answer is the only one; and a
    ///    crash from here on leaves a record that says an answer may already have gone, so a
    ///    restart never performs the operation a second time.
    ///
    /// `site` and `os_user` are where the connection runs, which the caller derived from the
    /// connection itself and never from the request.
    ///
    /// # Errors
    ///
    /// Returns what [`Broker::forward_native`] returns for a frame it would refuse, including a
    /// reverse operation whose table entry expects no response, which this host could not answer;
    /// and [`BrokerError::LedgerUnavailable`] when the record or the marker cannot be written.
    pub fn receive_upstream(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        site: kr_protocol::ids::EnvironmentId,
        os_user: &str,
        now: TimestampMs,
    ) -> Result<UpstreamArrival> {
        self.receive_marked_upstream(
            connection,
            frame,
            site,
            os_user,
            now,
            self.observation.privacy_mark(),
        )
    }

    fn receive_marked_upstream(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        site: kr_protocol::ids::EnvironmentId,
        os_user: &str,
        now: TimestampMs,
        privacy: observation::PrivacyMark,
    ) -> Result<UpstreamArrival> {
        let mut state = self.state();
        let forwarded = state.gateway.forward_native(connection, frame)?;
        let Some(operation) = state.reverse_operation(connection, &forwarded.method) else {
            let resource =
                self.record_and_offer_native(state, connection, &forwarded, frame, now, privacy)?;
            return Ok(UpstreamArrival::Forward {
                forwarded,
                resource,
            });
        };
        let Some(request) = forwarded
            .request
            .clone()
            .filter(|_| forwarded.expects_response)
        else {
            return Err(BrokerError::invalid(format!(
                "{} asks this host to perform {operation} without an identifier to answer on, \
                 and this host answers every operation it performs",
                forwarded.method
            )));
        };
        let held = state
            .gateway
            .connection(connection)
            .cloned()
            .ok_or_else(|| BrokerError::unknown(format!("no gateway connection {connection}")))?;
        let body = serde_json::from_slice::<serde_json::Value>(frame)
            .ok()
            .and_then(|body| body.as_object().cloned())
            .ok_or_else(|| BrokerError::invalid("a native frame is a JSON object"))?;
        let reverse = state.gateway.reverse_request(
            connection,
            request.upstream.clone(),
            operation,
            site,
            os_user,
        )?;
        let resource = state
            .record_native(
                connection,
                &forwarded,
                frame,
                now,
                self.observation.is_private(),
            )?
            .ok_or_else(|| BrokerError::invalid("a reverse request is recorded as a resource"))?;
        let grant = state
            .instances
            .get(&resource.application_instance_id)
            .and_then(|instance| instance.host_files.clone());
        let plan = crate::broker::host::Plan::decide(
            &body,
            &held.table.params_field,
            operation,
            grant.as_ref(),
            site,
            state.volatile.writes_are_durable(),
        );
        let transition = state
            .arbitration
            .plan_writer_dispatch(&request, Transmitter::Host)?;
        let durable = state.volatile.writes_are_durable();
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::Dispatched,
            None,
            OnStoreFault::CarryOn,
        )?;
        state.volatile.note_native_response();
        // A store that failed under the marker itself raised the fence, so the marker is in
        // memory only and the plan is decided again under the fence: a write that could not
        // record that it was about to run does not run.
        let plan = if durable && !state.volatile.writes_are_durable() {
            crate::broker::host::Plan::decide(
                &body,
                &held.table.params_field,
                operation,
                grant.as_ref(),
                site,
                false,
            )
        } else {
            plan
        };
        Ok(UpstreamArrival::Reverse(ReverseAdmission {
            reverse,
            resource_id: resource.resource_id,
            plan,
            shape: crate::broker::host::AnswerShape::of(&held.table),
        }))
    }

    /// Records what became of this host's own answer to a reverse request.
    ///
    /// An answer that reached the upstream for an operation whose outcome is known resolves the
    /// resource. Anything else leaves it uncertain: an answer that did not go, or went in part, and
    /// an operation that may have changed a file it did not finish with.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when this host does not hold the admission, and
    /// [`BrokerError::Arbitration`] when the resource has already ended.
    pub fn reverse_answered(
        &self,
        request: &DownstreamRequestId,
        to: PendingState,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        let mut state = self.state();
        let transition = state
            .arbitration
            .plan_writer_settled(request, Transmitter::Host, to)?;
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::HostAnswer,
            None,
            OnStoreFault::CarryOn,
        )
    }

    /// Grants one instance's upstream a directory it may ask this host to read, or to read and
    /// write, in.
    ///
    /// Section 11 keeps filesystem access a grant of its own, and this is that grant for reverse
    /// operations. It replaces whatever the instance held before.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn grant_host_files(
        &self,
        application_instance_id: ApplicationInstanceId,
        files: HostFiles,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.host_files = Some(std::sync::Arc::new(files));
        Ok(())
    }

    /// Returns the directory one instance's upstream may ask this host to read or write in, where
    /// one is granted.
    #[must_use]
    pub fn host_files(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Option<std::sync::Arc<HostFiles>> {
        self.state()
            .instances
            .get(&application_instance_id)
            .and_then(|instance| instance.host_files.clone())
    }

    /// Withdraws one instance's granted host directory.
    ///
    /// Nothing new is admitted under it from here. An operation already admitted holds the grant
    /// it was decided under until it finishes, because it was already running.
    pub fn withdraw_host_files(&self, application_instance_id: ApplicationInstanceId) {
        if let Some(instance) = self.state().instances.get_mut(&application_instance_id) {
            instance.host_files = None;
        }
    }

    /// Admits one request or notification the native client is making of its own upstream.
    ///
    /// The native client and the upstream are two ends of one connection, and a frame the client
    /// writes changes upstream state exactly as a frame the upstream writes does. So it goes
    /// through the same admission rather than straight onto the socket: the method is classified
    /// with the table this host pinned, the bytes are retained as a source event of the instance
    /// (unless the method is one the table classes as carrying a credential, whose bytes are
    /// forwarded whole and kept nowhere), the intent is recorded before anything is written, and a
    /// method the table does not classify suspends this instance's rich mutations *first*. Section
    /// 11 forbids an unclassified request acting while rich mutations stay enabled, and the order
    /// here is what makes that true rather than likely.
    ///
    /// The caller writes the frame and then reports what happened through
    /// [`Broker::client_request_settled`].
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when the connection is not a worker-launched
    /// native one, [`BrokerError::UnknownSubject`] when the connection or its instance is not one
    /// this broker holds, [`BrokerError::InvalidArgument`] when the frame names no method, and
    /// [`BrokerError::LedgerUnavailable`] when the intent cannot be recorded.
    pub fn admit_client_request(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        upstream_request_id: Option<&UpstreamRequestId>,
        now: TimestampMs,
    ) -> Result<ClientRequest> {
        self.admit_marked_client_request(
            connection,
            frame,
            upstream_request_id,
            now,
            self.observation.privacy_mark(),
        )
    }

    fn admit_marked_client_request(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        upstream_request_id: Option<&UpstreamRequestId>,
        now: TimestampMs,
        privacy: observation::PrivacyMark,
    ) -> Result<ClientRequest> {
        let mut state = self.state();
        let (method, classification) = state.gateway.classify_native(connection, frame)?;
        let application_instance_id = state
            .gateway
            .connection(connection)
            .map(|held| held.application_instance_id)
            .ok_or_else(|| BrokerError::unknown(format!("no gateway connection {connection}")))?;
        let instance = state
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let binding_revision = instance.binding_revision;
        let source_generation = instance.source_generation;
        let source = SourceEventHandle::new(format!("src-{}", kr_ipc::new_uuid()))
            .map_err(|error| BrokerError::invalid(format!("source handle: {error}")))?;
        // A frame that carries a credential is forwarded as it is and kept nowhere, so the handle
        // the intent names is one nothing was retained under.
        let source_frame = (!classification.carries_credentials())
            .then(|| SourceFrame::new(source.clone(), source_generation, frame, now))
            .transpose()?;
        let intent = crate::broker::ledger::ClientIntent {
            intent_id: Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes()),
            application_instance_id,
            connection,
            upstream_request_id: upstream_request_id.cloned(),
            method: method.clone(),
            classification,
            source: source.clone(),
            outcome: crate::broker::ledger::ClientRequestOutcome::Recorded,
            recorded_at: now,
        };
        // Recorded before the bytes, exactly as an upstream request is. A crash between the two
        // leaves a row saying this host was about to forward something it could not classify,
        // which is the honest record; a row written afterwards would say nothing about the frame
        // that went out during the crash.
        let recorded = if state.volatile.writes_are_durable() {
            match state.ledger.record_client_intent(&intent) {
                Ok(()) => true,
                // The store failed under the terminal's own request. The fence goes up and the
                // request is still carried: the native path does not wait on the store that failed.
                Err(BrokerError::StoreFault { detail }) => {
                    state.fence(&detail, now);
                    false
                }
                Err(error) => return Err(error),
            }
        } else {
            false
        };
        // The native path keeps working while the journal is faulted, and the gap records that it
        // did.
        state.volatile.note_native_request();
        let suspends_rich_mutations = classification.suspends_rich_mutations();
        let open = state.stream_admit(
            connection,
            application_instance_id,
            &method,
            frame,
            upstream_request_id.map(|id| (id, privacy)),
            suspends_rich_mutations,
        );
        let recorder = state.connection_package(connection);
        if let Some(instance) = state.instances.get_mut(&application_instance_id) {
            if suspends_rich_mutations {
                instance.rich_suspension = Some(format!(
                    "{method} is not classified by this connector's table, so what the terminal \
                     asked for is unknown"
                ));
            }
            // A private request still has a live correlation and durable
            // intent, but its bytes cannot become a retained source.
            if let Some(source_frame) = source_frame
                && self.observation.unchanged_since(privacy)
            {
                instance.retain(source_frame, recorder);
            }
        }
        Ok(ClientRequest {
            intent_id: intent.intent_id,
            recorded,
            application_instance_id,
            binding_revision,
            method,
            classification,
            source,
            suspends_rich_mutations,
            open,
        })
    }

    /// Returns every request of the native client's this host recorded, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the records cannot be read.
    pub fn client_requests(&self) -> Result<Vec<crate::broker::ledger::ClientIntent>> {
        self.state().ledger.client_intents()
    }

    /// Records what became of one admitted client request.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the record cannot be written.
    pub fn client_request_settled(
        &self,
        request: &ClientRequest,
        outcome: crate::broker::ledger::ClientRequestOutcome,
    ) -> Result<()> {
        let mut state = self.state();
        // A request whose bytes never went was never seen by the server and leaves nothing behind;
        // one that went in part may have been read, and what became of it is unknown.
        if let Some(open) = request.open.as_ref() {
            let given_up = match outcome {
                crate::broker::ledger::ClientRequestOutcome::Unsent => Some(false),
                crate::broker::ledger::ClientRequestOutcome::Uncertain => Some(true),
                _ => None,
            };
            if let Some(unknown) = given_up {
                let application_instance_id = request.application_instance_id;
                state.stream_given_up(application_instance_id, open, unknown, kr_ipc::now_ms());
            }
        }
        if !request.recorded || !state.volatile.writes_are_durable() {
            return Ok(());
        }
        match state
            .ledger
            .settle_client_intent(request.intent_id, outcome)
        {
            Ok(()) => Ok(()),
            // A settlement the store could not take is not a settlement to drop quietly. The
            // fault raises the fence, and the gap it opens is the record that what happened to
            // this request in the interval was not written; a restart reads the intent as one
            // whose bytes may have gone.
            Err(BrokerError::StoreFault { detail }) => {
                state.fence(&detail, kr_ipc::now_ms());
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Admits the native client's own answer to be forwarded, exclusively.
    ///
    /// This is what makes a native answer win during encoding. The admission is taken **before**
    /// the bytes go, and it is the same one admission a rich answer takes at
    /// [`Broker::admit_approval`]: whichever writer reaches it first may transmit, and the other
    /// is refused rather than recorded as a competing answer afterwards. A rich answer that
    /// reaches its recheck after this is told the resolved state.
    ///
    /// The caller forwards [`NativeAnswer::frame`] and then reports what happened through
    /// [`Broker::native_answer_sent`] or [`Broker::native_answer_uncertain`].
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the response carries no correlation
    /// identifier, [`BrokerError::Arbitration`] when the resource has already ended, and
    /// [`BrokerError::PermissionDenied`] when a rich answer already holds the one admission.
    pub fn admit_native_answer(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
    ) -> Result<NativeAnswer> {
        let mut state = self.state();
        let request = state.gateway.correlate_response(connection, frame)?;
        let transition = state
            .arbitration
            .plan_writer_dispatch(&request, Transmitter::Native)?;
        let resource_id = transition.resource.resource_id;
        // The marker before the bytes, exactly as the rich path does it. A crash between them
        // leaves a record saying an answer may already have gone, which is what stops a restart
        // from sending a second one.
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::Dispatched,
            None,
            OnStoreFault::CarryOn,
        )?;
        state.volatile.note_native_response();
        Ok(NativeAnswer {
            request,
            resource_id,
            frame: frame.to_vec(),
        })
    }

    /// Stops the next approval answer before its dispatch marker is written, for this host's own
    /// tests: the reservation is held and nothing of the answer has gone.
    ///
    /// Returns the end that says the answer has arrived there and the end that lets it go on;
    /// dropping that end lets it go on too. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_marker(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .marker_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next call that takes an operation at the transport, on the thread that makes it,
    /// before the broker's checks are asked once more, for this host's own tests: the operation is
    /// admitted, its permit is taken and nothing has gone.
    ///
    /// Returns the end that says the call has arrived there and the end that lets it go on. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_submit(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .submit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next approval answer between its permit's last check and its dispatch marker's
    /// commit, on the thread that makes the commit, for this host's own tests: the answer is
    /// admitted, its permit is taken, and the marker has not asked its own last checks.
    ///
    /// Returns the end that says the answer has arrived there and the end that lets it go on. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_the_marker_commit(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .commit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Stops the next call that takes an operation at a channel's queue, on the thread that makes
    /// it, after the queue has taken the operation and before the call returns, for this host's
    /// own tests: the answer is queued and the caller has not been told.
    ///
    /// Returns the end that says the call has arrived there and the end that lets it go on. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_after_queueing(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .queued_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Says, for this host's own tests, when the next write of the broker's ledger begins to wait
    /// for another connection's lock: the end that carries the signal.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn signal_next_ledger_lock_wait(&self) -> tokio::sync::oneshot::Receiver<()> {
        self.state().ledger.signal_next_writer_lock_wait()
    }

    /// Waits, blocking this thread, at an armed pause before an answer's marker is committed.
    #[cfg(feature = "testing")]
    pub(crate) fn at_commit_pause(&self) {
        let armed = self
            .commit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// Makes the gate one transport call is made through, which a caller that stops waiting for
    /// the call decides with.
    #[must_use]
    pub(crate) fn submit_gate(&self) -> Arc<SubmitGate> {
        let gate = Arc::new(SubmitGate::default());
        #[cfg(feature = "testing")]
        gate.arm_after_queueing(
            self.queued_pause
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        gate
    }

    /// Waits, blocking this thread, at an armed pause before the transport's call.
    #[cfg(feature = "testing")]
    pub(crate) fn at_submit_pause(&self) {
        let armed = self
            .submit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// Waits at an armed pause before an answer's dispatch marker, for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) async fn at_marker_pause(&self) {
        let armed = self
            .marker_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }

    /// No pause is ever armed in a shipped build.
    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_async)]
    pub(crate) async fn at_marker_pause(&self) {}

    /// The wall clock reading that an operation's resource deadline is compared with where its
    /// effect lands.
    #[cfg(not(feature = "testing"))]
    pub(crate) fn deadline_now(&self) -> TimestampMs {
        kr_ipc::now_ms()
    }

    /// The same reading, which this host's own tests can hold at an instant of their own with
    /// [`Broker::hold_clock_at`].
    #[cfg(feature = "testing")]
    pub(crate) fn deadline_now(&self) -> TimestampMs {
        self.held_clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or_else(kr_ipc::now_ms)
    }

    /// Holds the clock that resource deadlines are compared with where an effect lands at `now`,
    /// or lets it run again, for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn hold_clock_at(&self, now: Option<TimestampMs>) {
        *self
            .held_clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = now;
    }

    /// Says whether a response the native client wrote answers a request that has already been
    /// taken by another answer or has ended, and where that request stands.
    ///
    /// It is asked after [`Broker::admit_native_answer`] refused the response, to tell an answer
    /// that came too late from a frame the connection cannot carry.
    #[must_use]
    pub fn answer_arrived_late(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
    ) -> Option<(PendingResourceId, PendingState)> {
        let state = self.state();
        let request = state.gateway.correlate_response(connection, frame).ok()?;
        let pending = state.arbitration.by_request(&request)?;
        (pending.resource.state.is_terminal() || pending.transmitter.is_some())
            .then_some((pending.resource.resource_id, pending.resource.state))
    }

    /// Records that an admitted native answer reached the upstream.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when the native writer does not hold the
    /// admission, and [`BrokerError::Arbitration`] when the resource has already ended.
    pub fn native_answer_sent(
        &self,
        answer: &NativeAnswer,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        self.settle_native(answer, PendingState::Resolved, now)
    }

    /// Commits the dispatch marker for one claim, immediately before its bytes go.
    ///
    /// Section 24 puts the durable marker before the effect: once this returns, a restart reads
    /// the resource back as one an answer may already have gone for, so no second answer is sent.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Arbitration`] when this claim does not hold the resource's
    /// transmission admission, and [`BrokerError::LedgerUnavailable`] when the marker cannot be
    /// written.
    fn commit_dispatch(
        &self,
        claim: &Claim,
        against: &AdmittedAgainst,
        request: &UpstreamRequest,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        let mut state = self.state();
        // A fence raised between the admission and this marker is a fence the answer is behind:
        // a marker this host cannot write is one it does not try to.
        state.volatile.require_rich_work()?;
        let transition = state.arbitration.plan_dispatched(claim)?;
        // The last asks, under the lock that stays held across the write below: what the
        // admission was checked against, and the two deadlines on clocks read here, not on the
        // reading the caller took before it waited for this lock. Nothing but the event's
        // construction stands between them and the write.
        state.checks(
            against,
            request,
            self.deadline_now(),
            crate::broker::methods::Ask::Again,
        )?;
        // The resource's own state does not change here: it was claimed and stays claimed. What
        // changes is the marker, and that is a durable change like any other, so the event that
        // announces it is written in the same transaction and published with it.
        let event = state.next_transition_event(
            &transition.resource,
            now,
            crate::broker::ledger::TransitionCause::Dispatched,
            Some(claim.actor_id.clone()),
        );
        // The deadlines are asked once more inside the write, after its lock is held: a write that
        // waits for another connection's lock waits on, and a deadline can pass in that wait.
        state.stored(now, "a dispatch marker", |ledger| {
            ledger.mark_dispatched(&transition.resource, &event, || {
                against.require_in_time(self.deadline_now())
            })
        })?;
        state.remember(&event);
        let resource = state.arbitration.commit(transition)?;
        state.publish(&resource, &event);
        Ok(resource)
    }

    /// Records that an admitted native answer went and nothing confirmed it.
    ///
    /// # Errors
    ///
    /// Returns the same failures [`Broker::native_answer_sent`] does.
    pub fn native_answer_uncertain(
        &self,
        answer: &NativeAnswer,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        self.settle_native(answer, PendingState::Uncertain, now)
    }

    fn settle_native(
        &self,
        answer: &NativeAnswer,
        to: PendingState,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        let mut state = self.state();
        let transition =
            state
                .arbitration
                .plan_writer_settled(&answer.request, Transmitter::Native, to)?;
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::NativeAnswer,
            None,
            OnStoreFault::CarryOn,
        )
    }

    /// Admits one native answer, forwards it and records what happened, in that order.
    ///
    /// The order is the contract and this is where a transport gets it for free: nothing is
    /// forwarded until the one admission is held, and the outcome is recorded only after the
    /// forwarding has been attempted. A send that fails leaves the resource uncertain, because an
    /// answer whose fate nobody can establish is never answered a second time.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::admit_native_answer`] refuses, and whatever `send` refuses.
    pub fn native_answer_through(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
        send: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<PendingResource> {
        let answer = self.admit_native_answer(connection, frame, now)?;
        match send(&answer.frame) {
            Ok(()) => self.native_answer_sent(&answer, now),
            Err(error) => {
                let _ = self.native_answer_uncertain(&answer, now);
                Err(error)
            }
        }
    }

    /// Verifies a decoder's interpretation of a request this broker already holds.
    ///
    /// The checks are made in this order, and the order is the argument:
    ///
    /// 1. **Role.** Does this binding hold the approval-interpreter grant, is there a trust record
    ///    granted to this exact package, and does it cover this method? A display-only component
    ///    stops here.
    /// 2. **Schema policy.** Is the projection written against a schema version the trust covers,
    ///    with decisions this trust permits? An interpretation outside the policy is not one this
    ///    trust was granted for.
    /// 3. **Binding, package and generation.** The frame is looked up by its handle in this
    ///    binding's own instance, so nothing the caller says about its generation or digest is
    ///    believed; the package whose table recorded it must be the one this binding runs, at the
    ///    same bytes; and a frame from an execution that has gone is refused.
    /// 4. **Non-reuse.** Consuming the source, recording the decoder and making the row actionable
    ///    are one transaction, keyed by the broker's own event identity. A decoder gets one
    ///    interpretation per event, and the claim is durable so a restart does not reopen it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Grant`] or [`BrokerError::PermissionDenied`] for a role the binding
    /// does not have, [`BrokerError::Trust`] for a projection outside the schema policy,
    /// [`BrokerError::UnknownSubject`] for a binding, instance or resource this broker does not
    /// hold, and [`BrokerError::PreconditionFailed`] for a stale generation or a reused source.
    pub fn interpret(
        &self,
        binding_id: BrokerBindingId,
        resource_id: PendingResourceId,
        projection: DecodedProjection,
        deadline_ms: Option<TimestampMs>,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        self.state()
            .interpret_in(binding_id, resource_id, projection, deadline_ms, now)
    }

    /// Returns the decoder entry behind one pending resource.
    ///
    /// This is what a person is shown beside an approval: whose package interpreted which bytes,
    /// the bytes themselves, and the exact decisions it offered.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the record cannot be read.
    pub fn decoding(&self, resource_id: PendingResourceId) -> Result<Option<DecoderLedgerEntry>> {
        self.state().ledger.decoding(resource_id)
    }

    // -- action tokens ------------------------------------------------------------------------

    /// Issues an action token for one invocation.
    ///
    /// Everything the invocation names is checked against what this broker holds *now*: that the
    /// binding is bound to the instance the invocation acts on, that the binding holds the grant,
    /// that its rich capabilities are not disabled, that the instance is not suspended, and that
    /// the revision the caller prepared against is the one in force.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the binding or instance is unknown,
    /// [`BrokerError::Grant`] when the grant is not held, [`BrokerError::StaleBinding`] when the
    /// revision has moved, and [`BrokerError::RichWorkFenced`] when rich work is fenced.
    pub fn issue_token(
        &self,
        binding_id: BrokerBindingId,
        invocation: &Invocation,
        now: TimestampMs,
    ) -> Result<ActionToken> {
        self.state().issue_token_in(binding_id, invocation, now)
    }

    /// Returns how many action tokens this broker has issued in all, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tokens_issued(&self) -> u64 {
        self.state().tokens.issued()
    }

    /// Spends an action token against a returned effect plan.
    ///
    /// The bindings are checked, then the authority is checked again against the present: the
    /// issuing binding still exists, still holds the grant it was issued under, is not disabled,
    /// and the instance is still live, unsuspended and at the revision the token names.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Token`] when the token is unknown, spent, or bound to something
    /// other than what was presented, and the same authority failures [`Broker::issue_token`]
    /// returns.
    pub fn spend_token(&self, claim: &ActionTokenClaim) -> Result<ActionToken> {
        self.state().spend_token_in(claim)
    }

    // -- launch profiles ----------------------------------------------------------------------

    /// Prepares a launch against the current idle-shell boundary.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Launch`] when the boundary is not the idle root shell,
    /// [`BrokerError::InvalidArgument`] when a live instance holds a profile of the same
    /// identifier, and [`BrokerError::LedgerUnavailable`] when the profile cannot be recorded.
    pub fn prepare_launch(
        &self,
        profile: LaunchProfile,
        against: ForegroundMark,
        saved_conversation: Option<String>,
    ) -> Result<LaunchIntent> {
        let mut state = self.state();
        // Refuse first, write second, keep third, as an execution does.
        let intent = state
            .profiles
            .prepare(profile, against, saved_conversation)?;
        state.stored(kr_ipc::now_ms(), "a launch profile", |ledger| {
            ledger.put_profile(&intent.profile, None)
        })?;
        state.profiles.keep(intent.profile.clone());
        Ok(intent)
    }

    /// Executes a prepared launch, or refuses it, and reserves its instance for it.
    ///
    /// What comes back is the launch's hold on the instance: it registers the instance through
    /// [`LaunchReservation::register`], and dropping it gives back what this took.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Launch`] with the refusal that applies, and
    /// [`BrokerError::InvalidArgument`] when the identifier is already held or a live instance
    /// holds a profile of the intent's identifier.
    pub fn execute_launch(
        &self,
        intent: &LaunchIntent,
        now: &ForegroundMark,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<LaunchReservation<'_>> {
        let mut state = self.state();
        // Refuse first, write second, publish third. A reservation published before its record
        // was written would outlive a failed write, and the retry would be refused for a launch
        // that never happened.
        state.check_unheld(application_instance_id)?;
        state
            .profiles
            .check_executable(intent, now, application_instance_id)?;
        // The conversation is claimed on the host before anything is written, so a launch that
        // another session's execution holds the conversation of leaves nothing behind, and a
        // write that fails gives the claim back by dropping it.
        let claim = state.profiles.claim(intent)?;
        state.stored(kr_ipc::now_ms(), "a launch profile", |ledger| {
            ledger.put_profile(&intent.profile, Some(application_instance_id))
        })?;
        let profile = state
            .profiles
            .execute(intent, now, application_instance_id, claim)?;
        let token = state.next_launch;
        state.next_launch = state.next_launch.saturating_add(1);
        state.launches.insert(application_instance_id, token);
        Ok(LaunchReservation::new(
            self,
            application_instance_id,
            profile,
            token,
        ))
    }

    /// Returns the profile one instance was launched under.
    #[must_use]
    pub fn profile_of(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Option<LaunchProfile> {
        self.state()
            .profiles
            .profile_of(application_instance_id)
            .cloned()
    }

    /// Returns the profile this broker keeps under one identifier, whether or not an instance
    /// holds it, for a case that asks if a preparation that failed was kept.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn kept_profile(&self, profile_id: &LaunchProfileId) -> Option<LaunchProfile> {
        self.state().profiles.profile(profile_id).cloned()
    }

    /// Has this broker claim the conversations its instances own on the host, so that no other
    /// session of the user runs against one of them as well.
    ///
    /// A broker without them knows only its own session's instances. It applies to the
    /// conversations claimed from here on, so the worker sets it before it serves anything.
    pub fn set_host_claims(&self, claims: crate::broker::host_claims::HostClaims) {
        self.state().profiles.set_host_claims(claims);
    }

    /// Records that a server is about to be started for one instance.
    ///
    /// From here until the server is recorded ([`ServerStart::recorded`] and
    /// [`Broker::set_instance_backend`]) or the returned guard is dropped without that, an
    /// instance that ends keeps the host's claims on its conversations, since a process may be
    /// running against them that the broker has no record of yet. Dropping the guard gives the
    /// start up, as a start that fails or is cancelled with its admission must.
    ///
    /// # Errors
    ///
    /// Returns the refusal for an identifier no instance has: the instance ended, and no server
    /// is started for it.
    pub fn server_starting(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<ServerStart<'_>> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.server_starting = true;
        Ok(ServerStart {
            broker: self,
            application_instance_id,
            recorded: false,
        })
    }

    /// Records that no server was started after all: the start failed before a process existed.
    fn server_not_started(&self, application_instance_id: ApplicationInstanceId) {
        let mut state = self.state();
        if let Some(instance) = state.instances.get_mut(&application_instance_id) {
            instance.server_starting = false;
        } else {
            state
                .retiring
                .retain(|waiting| !waiting.is(application_instance_id, None));
        }
    }

    /// Records that the retirement of `server`, which was started for one instance, is over, and
    /// whether what the server started is gone (`emptiness`).
    ///
    /// A conversation an instance owned is free for another session only when what ran against it
    /// is gone, and that is the later of two things: the instance's end and this. Whichever comes
    /// second lets go of the host's claims, but only for [`server::Emptiness::Empty`]. When
    /// something survived the retirement, or the retirement could not tell, the claims are kept
    /// until this worker ends. A retirement is of one server: the retirement of an earlier
    /// server of an instance that was launched again under the same identifier settles nothing
    /// of the later one's.
    pub fn server_retired(
        &self,
        application_instance_id: ApplicationInstanceId,
        server: &ProcessStartIdentity,
        emptiness: server::Emptiness,
    ) {
        let mut state = self.state();
        if let Some(instance) = state.instances.get_mut(&application_instance_id)
            && instance.backend.as_ref() == Some(server)
        {
            instance.server_retired = Some(emptiness);
        }
        let (done, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut state.retiring)
            .into_iter()
            .partition(|waiting| waiting.is(application_instance_id, Some(server)));
        state.retiring = waiting;
        if emptiness != server::Emptiness::Empty {
            for done in done {
                state.stranded.extend(done.claims);
            }
        }
    }

    /// Returns which instance owns the live execution of one saved conversation.
    #[must_use]
    pub fn conversation_owner(&self, saved_conversation: &str) -> Option<ApplicationInstanceId> {
        self.state().profiles.owner_of(saved_conversation)
    }

    // -- capability evidence ------------------------------------------------------------------

    /// Records one capability record.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Capability`] when the record breaks a rule or is not newer than the
    /// one held, and [`BrokerError::InvalidArgument`] when the instance holds an image refusal.
    pub fn record_capability(&self, record: InstanceCapabilityRecord) -> Result<()> {
        let mut state = self.state();
        state.check_evidence_identity(&record)?;
        state.capabilities.record(record)
    }

    /// Records the result of a probe the host ran.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the probe was not one the host would run or
    /// the instance holds an image refusal.
    pub fn record_probe(&self, probe: &Probe, record: InstanceCapabilityRecord) -> Result<()> {
        let mut state = self.state();
        state.check_evidence_identity(&record)?;
        state.capabilities.record_probe(probe, record)
    }

    /// Returns one installation's capability map.
    #[must_use]
    pub fn capabilities(&self, application_instance_id: ApplicationInstanceId) -> CapabilityMap {
        self.state().capabilities.map(application_instance_id)
    }

    // -- arbitration --------------------------------------------------------------------------
    //
    // The four steps below — claim, admit, mark, settle — are the broker's own, and nothing
    // outside it reaches them. Section 11 gives a resource one resolution, and the whole of that
    // guarantee is that the caller that settles is the caller that was admitted and transmitted:
    // a sequence that claimed a resource and resolved it without an execution permit would settle
    // a resource no answer had gone for. The way in is `admit_approval`, which reserves the
    // resource and hands back the permit, and `record_approval`, which marks, transmits and
    // settles under it; `abandon` gives an unspent reservation back.

    /// Resolves a claimed resource: the upstream confirmed the answer.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Arbitration`] or [`BrokerError::PermissionDenied`] as the claim
    /// requires.
    fn resolve(&self, claim: &Claim, now: TimestampMs) -> Result<PendingResource> {
        let mut state = self.state();
        let transition = state.arbitration.plan_resolve(claim)?;
        let actor_id = Some(claim.actor_id.clone());
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::RichAnswer,
            actor_id,
            OnStoreFault::CarryOn,
        )
    }

    /// Gives a claim back, because nothing was dispatched under it.
    ///
    /// A caller whose answer was refused between the claim and the dispatch releases it here, so
    /// the resource is answerable again rather than stuck behind a claim nobody will spend.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Arbitration`] when an answer has already gone for the resource.
    pub fn release_claim(&self, claim: &Claim, now: TimestampMs) -> Result<PendingResource> {
        self.state().release_claim_in(claim, now)
    }

    /// Gives a marked claim back, because the transport proves that no byte of the answer was
    /// queued.
    ///
    /// The marker is committed before the transport is asked, so a failure after it is uncertain
    /// unless the transport can prove nothing went. Where it can, the answer never left this host
    /// and the claim goes back with its marker: the resource is answerable again while its
    /// connection is open, and cancelled once it has closed, as a closing connection cancels a
    /// resource no answer went for.
    ///
    /// The give-back is refused when the store cannot record it, and the claim is left as it was:
    /// a marker cleared in memory and set in the row would refuse every later answer while memory
    /// says the request is pending, and the recovery that writes the gap keeps a marker a
    /// concurrent answer may have set. The caller leaves the resource uncertain then, as dropping
    /// the claim does.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Arbitration`] or [`BrokerError::PermissionDenied`] as the claim
    /// requires: a resource that a closing connection has already settled is settled, and what it
    /// was settled as is the truthful state. Returns [`BrokerError::LedgerUnavailable`] while the
    /// journal is faulted and [`BrokerError::StoreFault`] when the write fails.
    pub(crate) fn unsent(&self, claim: &Claim, now: TimestampMs) -> Result<PendingResource> {
        let mut state = self.state();
        let transition = {
            let gateway = &state.gateway;
            state
                .arbitration
                .plan_unsent(claim, |connection| gateway.contains(connection))?
        };
        let actor_id = Some(claim.actor_id.clone());
        // Clearing the marker is not carried in memory when the store cannot record it: the row
        // would keep the marker and memory would not, and the recovery keeps a marker it finds
        // set. The claim stays where it was, and the caller leaves the resource uncertain.
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::RichClaim,
            actor_id,
            OnStoreFault::Refuse,
        )
    }

    /// Leaves a claimed resource uncertain: an answer went and nothing confirmed it.
    ///
    /// # Errors
    ///
    /// Returns the same failures [`Broker::resolve`] does.
    fn uncertain(&self, claim: &Claim, now: TimestampMs) -> Result<PendingResource> {
        let mut state = self.state();
        let transition = state.arbitration.plan_uncertain(claim)?;
        let actor_id = Some(claim.actor_id.clone());
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::RichAnswer,
            actor_id,
            OnStoreFault::CarryOn,
        )
    }

    /// Records that the upstream answered or withdrew a request itself.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] or [`BrokerError::Arbitration`] as the state
    /// requires.
    pub fn upstream_resolved(
        &self,
        request: &DownstreamRequestId,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        let mut state = self.state();
        let transition = state.arbitration.plan_upstream_resolved(request)?;
        state.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::Upstream,
            None,
            OnStoreFault::CarryOn,
        )
    }

    /// Returns one binding as it stands now.
    ///
    /// A grant is checked against this rather than against whatever was recorded when a component
    /// last acted, because a grant that has since been withdrawn is not a grant.
    #[must_use]
    pub fn binding_record(&self, binding_id: BrokerBindingId) -> Option<Binding> {
        self.state().bindings.get(&binding_id).cloned()
    }

    /// Returns one resource the live arbitration holds.
    ///
    /// That is every resource that can still happen and every settled one whose connection is
    /// still open. A settlement is final once its connection has gone, and the ledger's record,
    /// read with [`Broker::recorded`], is then the only one.
    #[must_use]
    pub fn pending(&self, resource_id: PendingResourceId) -> Option<PendingResource> {
        self.state()
            .arbitration
            .get(resource_id)
            .map(|pending| pending.resource.clone())
    }

    /// Returns what the ledger records about one resource, resolved or not.
    ///
    /// [`Broker::pending`] reads the live arbitration, which holds what can still happen. This
    /// reads what was written down, which is how a resolved or uncertain resource is inspected
    /// after the live record has gone.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the read fails.
    pub fn recorded(&self, resource_id: PendingResourceId) -> Result<Option<PendingResource>> {
        self.state().ledger.pending(resource_id)
    }

    /// Returns every pending resource this broker currently holds.
    #[must_use]
    pub fn pending_resources(&self) -> Vec<PendingResource> {
        self.state()
            .arbitration
            .iter()
            .map(|pending| pending.resource.clone())
            .collect()
    }

    // -- volatile-native mode -----------------------------------------------------------------

    /// Refuses a rich operation while rich work is fenced, and counts the refusal in the gap.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::RichWorkFenced`] while the gateway is fenced or recovering.
    pub fn require_rich_work(&self) -> Result<()> {
        let mut state = self.state();
        if let Err(error) = state.volatile.require_rich_work() {
            state.volatile.note_fenced();
            return Err(error);
        }
        Ok(())
    }

    /// Returns the gateway's current durability mode.
    #[must_use]
    pub fn mode(&self) -> kr_protocol::gateway::GatewayMode {
        self.state().volatile.mode()
    }

    /// Returns the evidence gap that is open, while one is.
    #[must_use]
    pub fn gap(&self) -> Option<kr_protocol::gateway::EvidenceGap> {
        self.state().volatile.gap().cloned()
    }

    /// Commits the gap and what lived inside it, and owes each connection a reconciliation.
    ///
    /// Recovery is two steps because it can fail halfway. This is the first: the journal has
    /// written its own gap and called itself healthy again, and this commits the broker's gap and
    /// every resource the gap touched, in whatever state each actually reached. Rich work does not
    /// come back here; it comes back when every connection that still had an unresolved resource
    /// has been reconciled, which is [`Broker::reconcile_owed`].
    ///
    /// The fence stays up while the gap is written, and the write is made off the broker's lock
    /// through the recovery's own connection, so native arbitration never waits on a store that
    /// has only just come back. Native work carried meanwhile belongs in the gap too: the gap is
    /// read again after each write, and the fence is left, under the lock and without a write,
    /// only once what was written is everything the gap holds.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::RichWorkFenced`] while the journal condition is faulted, when it
    /// faulted again while the gap was being written, and when native work changed the gap on
    /// every pass; [`BrokerError::InvalidArgument`] when the gateway is not fenced; and
    /// [`BrokerError::StoreFault`] when the gap cannot be written. The fence stays up in every one
    /// of those cases.
    pub fn recover(&self, now: TimestampMs) -> Result<VolatileTransition> {
        // One recovery at a time. The recorder is held for the whole of it, and the broker's lock
        // only while the gap is read and while the fence is left, never across a write.
        let mut recorder = self
            .recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut written: Vec<(PendingResource, Option<BrokerBindingId>, bool)> = Vec::new();
        for _ in 0..RECOVERY_PASSES {
            let (records, packages, closing, row, applied) = {
                let state = self.state();
                state.may_recover()?;
                let mut closing = state.volatile.gap().cloned().ok_or_else(|| {
                    BrokerError::invalid("the gateway is fenced with no gap open")
                })?;
                closing.closed_at = Nullable::some(now);
                let records = state.arbitration.volatile_records();
                let packages = state.packages_of(&records);
                (
                    records,
                    packages,
                    closing,
                    state.volatile.row(),
                    state.faults_applied,
                )
            };
            #[cfg(feature = "testing")]
            self.wait_at_recovery_pause();
            // What an earlier pass wrote is not written again; what changed since is.
            let fresh: Vec<_> = records
                .iter()
                .filter(|record| !written.contains(record))
                .cloned()
                .collect();
            // A transition made while the journal was faulted was announced and not recorded, so
            // the ledger's last event about a resource can say less than the state it reaches
            // here. Each such resource is given the event that says so, written with its state,
            // and numbered above everything the broker spent while the journal was out: a
            // consumer that follows the ledger reads the end of what it saw begin. Its parent is
            // the last event the ledger holds about the resource, which is the last one a consumer
            // can have read.
            let owed = match recorder.as_ref() {
                Some(recorder) => recorder.records_without_their_event(&fresh)?,
                None => self.state().ledger.records_without_their_event(&fresh)?,
            };
            let events: Vec<_> = {
                let mut state = self.state();
                owed.iter()
                    .map(|(position, parent)| {
                        let mut event = state.next_transition_event(
                            &fresh[*position].0,
                            now,
                            crate::broker::ledger::TransitionCause::Reconciliation,
                            None,
                        );
                        event.parent_sequence = *parent;
                        event
                    })
                    .collect()
            };
            let sequence = match recorder.as_mut() {
                Some(recorder) => {
                    recorder.commit_recovery(&fresh, &packages, &closing, row, &events)?
                }
                // A ledger held in memory: one connection, no file, nothing to wait on.
                None => self
                    .state()
                    .ledger
                    .commit_recovery(&fresh, &packages, &closing, row, &events)?,
            };
            written = records;
            let mut state = self.state();
            for event in &events {
                state.remember(event);
            }
            // The row is the gap's from now on, so a later pass or a later recovery updates it
            // rather than writing a second gap for the same interval.
            state.volatile.set_row(sequence);
            if state.faults_applied != applied {
                return Err(BrokerError::RichWorkFenced {
                    detail:
                        "the journal failed again while the broker's gap was being written, so \
                             the fence stays up"
                            .to_owned(),
                });
            }
            state.may_recover()?;
            if state.arbitration.volatile_records() != written {
                continue;
            }
            let beginning = state.volatile.begin_recovery(now)?;
            // Every connection that still has an unresolved resource owes a reconciliation before
            // rich work comes back. Reconciling one says nothing about another's pending
            // identifiers.
            let owed: Vec<(ApplicationInstanceId, GatewayConnectionId)> = state
                .arbitration
                .iter()
                .filter(|pending| !pending.resource.state.is_terminal())
                .map(|pending| {
                    (
                        pending.resource.application_instance_id,
                        pending.resource.request.connection,
                    )
                })
                .collect();
            state.volatile.owe_reconciliation(owed);
            state.arbitration.clear_volatile_records();
            // What the gap settled is written now, so a settled resource of a connection that has
            // gone is final.
            state.forget_resolved();
            return Ok(beginning);
        }
        Err(BrokerError::RichWorkFenced {
            detail: "native work changed the gap on every pass while it was being written, so the \
                     fence stays up until the next recovery"
                .to_owned(),
        })
    }

    /// Stops the next recovery immediately before it writes the gap, for this host's own tests.
    ///
    /// The recovery has read the gap under the broker's lock and let the lock go by then, which is
    /// the interval in which native work has to go on. Returns the end that says the recovery has
    /// arrived there, and the end that lets it go on; dropping that end lets it go on too. The
    /// pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_recovery_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .recovery_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the armed pause, where one is armed.
    #[cfg(feature = "testing")]
    fn wait_at_recovery_pause(&self) {
        let pause = self
            .recovery_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = pause {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// Returns every gap the ledger holds, oldest first.
    ///
    /// A gap is written when a recovery commits it, so this is the record a reader of the ledger
    /// has of each interval the broker could not write down, open or closed.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::StoreFault`] when the ledger cannot be read.
    pub fn recorded_gaps(&self) -> Result<Vec<kr_protocol::gateway::EvidenceGap>> {
        self.state().ledger.gaps()
    }

    /// Reconciles every connection a recovery owes, and finishes the recovery when none is left.
    ///
    /// A connection that is open has had its upstream on the far side of this host's own owner
    /// for the whole of its life, and the host accounts for all of it: a connection that started
    /// inside the gap was recorded from its first request, and one that closed settled what it
    /// left at its end (see [`Broker::close_connection`]). Every request it made was recorded as
    /// it arrived and every answer went out through the writer that established what reached the
    /// socket, so what that upstream still holds is exactly what this host holds for the
    /// connection, unresolved: nothing it could say would add to it. Once none of the
    /// connection's answers is still in flight, its reconciliation is that list. A connection
    /// with an answer on its way is left for a later pass, because the answer's own writer is
    /// about to establish what reconciling now could only call uncertain.
    ///
    /// A connection that is not open is one nobody can reopen, so its upstream holds nothing:
    /// what it left unresolved is settled as its end settles it (cancelled for a request no
    /// answer went for, uncertain for one an answer went for) and its entry goes from what the
    /// recovery owes. Three cases reach this. A broker opened on a ledger that holds an
    /// unfinished recovery owes the connections of the process before it, and none is open. A
    /// broker opened on a ledger that holds unresolved requests and no recovery owes their
    /// connections to the next recovery, and none is open. And a settlement at a connection's end
    /// that failed for a reason that is not a store fault left its requests unresolved, and this
    /// pass makes it. A store fault at the end keeps the settlement in memory as a transition of
    /// the gap instead, which the recovery commits. This is the rule that no recovery waits for a
    /// connection that cannot come back.
    ///
    /// Its writes take the store's lock without waiting for it, so a store another connection is
    /// writing leaves this pass with nothing done and the next one tries again. A store that
    /// fails raises the fence, which drops what the recovery owed; the recovery that commits the
    /// gap again owes it afresh, and the pass after that tries again.
    /// Returns the transition back to normal operation when this finished the recovery.
    pub fn reconcile_owed(&self, now: TimestampMs) -> Option<VolatileTransition> {
        let mut state = self.state();
        if state.volatile.mode() != kr_protocol::gateway::GatewayMode::Recovering {
            return None;
        }
        let finished = state
            .promptly(|state| Ok(state.reconcile_owed_in(now)))
            .ok()
            .flatten();
        // A request a channel relayed while rich work was fenced was recorded and sent on, and could
        // not be read into an approval a person answers: the reader that asked was refused and does
        // not ask again. Rich work is back, so each request that nothing has read is read now.
        let unread: Vec<PendingResourceId> = if finished.is_some() {
            state
                .arbitration
                .iter()
                .filter(|pending| {
                    pending.resource.kind == kr_protocol::gateway::PendingKind::ReverseRpc
                        && pending.resource.state == PendingState::Pending
                        && !pending.resource.interpretation_verified
                })
                .map(|pending| pending.resource.resource_id)
                .collect()
        } else {
            Vec::new()
        };
        drop(state);
        // The recovery's end brought every binding to the admissions held, which can queue a
        // notice for the session's journal.
        if finished.is_some() {
            self.notices_ready.notify_one();
        }
        for resource_id in unread {
            // A request no binding may decode stays recorded and unanswerable here.
            let _ = self.interpret_request(resource_id, now);
        }
        finished
    }

    /// Announces, once, when the next recovery's write waits for the store's lock, for this
    /// host's own tests.
    ///
    /// The recovery writes through its own connection, and this is how a test knows that
    /// connection is waiting for the store, not merely about to write. It is compiled away in
    /// every shipped build.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for a ledger held in memory, which has no
    /// connection of the recovery's own, and [`BrokerError::StoreFault`] when the connection cannot
    /// be changed.
    #[cfg(feature = "testing")]
    pub fn announce_when_a_recovery_waits_for_the_store(
        &self,
    ) -> Result<std::sync::mpsc::Receiver<()>> {
        self.recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .ok_or_else(|| BrokerError::invalid("a ledger held in memory has no recorder"))?
            .announce_the_next_wait()
    }

    /// Makes every later write to this broker's ledger fail, or lets writes through again.
    ///
    /// The refusal is the store's own (`SQLITE_READONLY`), so the first write the broker attempts
    /// afterwards meets a real store failure, reports it to the journal condition and raises the
    /// fence exactly as a failing disk would. It is how this host's own tests fault the ledger in
    /// the middle of live traffic. It is compiled away in every shipped build.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::StoreFault`] when the setting cannot be applied.
    #[cfg(feature = "testing")]
    pub fn refuse_ledger_writes(&self, refuse: bool) -> Result<()> {
        // Both connections, so a recovery meets the same store the broker's own writes do.
        if let Some(recorder) = self
            .recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            recorder.refuse_writes(refuse)?;
        }
        self.state().ledger.refuse_writes(refuse)
    }

    // -- the gateway --------------------------------------------------------------------------

    /// Pins one connector's qualified tables for one installation.
    ///
    /// A table is qualified at installation, under the publisher's semantic trust grant, and this
    /// is what that qualification leaves behind. Both tables are held whole, because the core
    /// interprets frames with them: a table a connection supplied would be a package choosing how
    /// its own bytes are read.
    ///
    /// The declarative table's recorded digest is checked against the digest of what it declares,
    /// so the qualification names the semantics that were qualified rather than a label beside
    /// them. The tables are pinned with the installed package they came from, and a connection
    /// opened with them records its requests as that package's.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Table`] when either table is not one the core will interpret, which
    /// includes a declarative table whose digest is not the digest of its own content, and
    /// [`BrokerError::InvalidArgument`] when the declarative table names another package or
    /// publisher than the one it is pinned with.
    pub fn pin_table(
        &self,
        application_instance_id: ApplicationInstanceId,
        package: PackageIdentity,
        table: kr_protocol::gateway::DeclarativeTable,
        rich: kr_protocol::gateway::RichMethodTable,
    ) -> Result<()> {
        table.validate()?;
        rich.qualify(&table.upstream_protocol_version)?;
        if table.plugin_id != package.plugin_id || table.publisher_id != package.publisher_id {
            return Err(BrokerError::invalid(format!(
                "this table is {} from {}, and it is pinned with {} from {}: a table is pinned \
                 with the installed package it came from",
                table.plugin_id, table.publisher_id, package.plugin_id, package.publisher_id
            )));
        }
        self.state().pinned_tables.insert(
            (application_instance_id, table.plugin_id.clone()),
            PinnedTable {
                table,
                rich,
                package,
                reading: None,
            },
        );
        Ok(())
    }

    /// Pins what the core reads out of the stream and how it writes its operations, for tables
    /// pinned by [`Broker::pin_table`], without compiling a connector.
    ///
    /// A shipped build pins a connector's reading only by compiling its table. This is for a case
    /// that pins hand-made tables and says what they spell.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when no table is pinned for the package.
    #[cfg(feature = "testing")]
    pub fn pin_reading(
        &self,
        application_instance_id: ApplicationInstanceId,
        plugin_id: &PluginId,
        reading: reading::Reading,
    ) -> Result<()> {
        let mut state = self.state();
        let pinned = state
            .pinned_tables
            .get_mut(&(application_instance_id, plugin_id.clone()))
            .ok_or_else(|| {
                BrokerError::unknown(format!(
                    "no table of {plugin_id} is pinned for {application_instance_id}"
                ))
            })?;
        pinned.reading = Some(Arc::new(reading));
        Ok(())
    }

    /// Compiles one installed connector's table for the executable that runs and pins it for one
    /// instance.
    ///
    /// The tables are the ones
    /// [`native_tables`](crate::broker::connectors::InstalledConnector::native_tables) makes, so
    /// they are pinned to the version a signed record names for the executable's digest, and
    /// nothing is pinned for an executable no record names or a version the table is not qualified
    /// for. What comes back is what the connection over them is opened and framed with.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnsupportedCapability`] naming why the connector's table is not
    /// compiled for this executable, and whatever [`Broker::pin_table`] refuses.
    pub fn pin_compiled(
        &self,
        application_instance_id: ApplicationInstanceId,
        connector: &crate::broker::connectors::InstalledConnector,
        executable: &Digest256,
    ) -> Result<crate::broker::connectors::NativeTables> {
        let compiled = connector.native_tables(executable).map_err(|refusal| {
            BrokerError::UnsupportedCapability {
                detail: refusal.detail,
            }
        })?;
        self.pin_table(
            application_instance_id,
            connector.package().clone(),
            compiled.table.clone(),
            compiled.rich.clone(),
        )?;
        if let Some(pinned) = self
            .state()
            .pinned_tables
            .get_mut(&(application_instance_id, connector.plugin_id()))
        {
            pinned.reading = Some(Arc::clone(&compiled.reading));
        }
        Ok(compiled)
    }

    /// Returns what this host pinned for one installation's package.
    #[must_use]
    pub fn pinned_table(
        &self,
        application_instance_id: ApplicationInstanceId,
        plugin_id: &PluginId,
    ) -> Option<PinnedTable> {
        self.state()
            .pinned_tables
            .get(&(application_instance_id, plugin_id.clone()))
            .cloned()
    }

    /// Returns the digest a declarative table's own content has.
    ///
    /// This is what an installation records when it qualifies a table, and what
    /// [`Broker::pin_table`] checks the table's recorded digest against.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Table`] when the table cannot be encoded canonically.
    pub fn table_digest(table: &kr_protocol::gateway::DeclarativeTable) -> Result<Digest256> {
        table
            .canonical_digest()
            .map_err(|_| BrokerError::Table(kr_protocol::gateway::TableError::Unrepresentable))
    }

    /// Opens a native connection for a terminal this worker launched and authenticated.
    ///
    /// The connection names the connector package it speaks for, and the core interprets it with
    /// the tables this host pinned for that package. Nothing about the protocol travels with the
    /// connection.
    ///
    /// The product opens no connection through it. The program's own gateway socket opens with
    /// `Broker::open_launched_connection`, which authenticates the launch by the exchange its
    /// backend holds, and a bridge's channel opens with [`Broker::open_bridge_channel`]. This is
    /// the opening that takes the credential and the process as a caller presents them, and this
    /// host's own tests use it to connect a terminal without a real agent. It is visible to this
    /// crate's own tests, and to the integration suites through the `testing` feature. No shipped
    /// build compiles it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Table`] when the pinned tables do not qualify against the installed
    /// upstream version, and [`BrokerError::PermissionDenied`] when no table is pinned for the
    /// package or the presented credential and process identity are not the launch this broker
    /// made.
    #[cfg(any(test, feature = "testing"))]
    pub fn open_native_connection(
        &self,
        application_instance_id: ApplicationInstanceId,
        presented_credential: &[u8],
        process: &ProcessStartIdentity,
        plugin_id: &PluginId,
        installed_protocol_version: &str,
    ) -> Result<GatewayConnectionId> {
        self.open_native_as(
            application_instance_id,
            |launched| launched.authenticates(presented_credential, process),
            process,
            plugin_id,
            installed_protocol_version,
        )
    }

    /// Opens a native connection for a terminal the worker's own backend launched and admitted,
    /// which the kernel names on the connection: the terminal presents no credential, since the
    /// launcher presented the launch's and then became the terminal in place, so the exchange is
    /// the backend's own holder of it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Table`] when the pinned tables do not qualify against the installed
    /// upstream version, and [`BrokerError::PermissionDenied`] when no table is pinned for the
    /// package or the launch's exchange and the process are not the launch this broker made.
    #[cfg(unix)]
    pub(crate) fn open_launched_connection(
        &self,
        application_instance_id: ApplicationInstanceId,
        exchange: &crate::broker::process::Credential,
        process: &ProcessStartIdentity,
        plugin_id: &PluginId,
        installed_protocol_version: &str,
    ) -> Result<GatewayConnectionId> {
        self.open_native_as(
            application_instance_id,
            |launched| launched.authenticates_launch(exchange, process),
            process,
            plugin_id,
            installed_protocol_version,
        )
    }

    /// Opens the connection both native openings share. It is compiled where one of them is: the
    /// program's own gateway socket on Unix, and this host's own tests.
    #[cfg(any(unix, test, feature = "testing"))]
    fn open_native_as(
        &self,
        application_instance_id: ApplicationInstanceId,
        authenticated: impl FnOnce(&ManagedProcess) -> bool,
        process: &ProcessStartIdentity,
        plugin_id: &PluginId,
        installed_protocol_version: &str,
    ) -> Result<GatewayConnectionId> {
        let mut state = self.state();
        let instance = state
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let launched = instance.process.as_ref().ok_or_else(|| {
            BrokerError::denied(
                "this host did not launch this application, so nothing about it is a native \
                 connection it can authenticate",
            )
        })?;
        // Both halves. A session identifier that leaked is not a launch binding, and a process
        // that matches without the private exchange is not one either.
        if !authenticated(launched) {
            return Err(BrokerError::denied(
                "this connection does not present the launch binding and the private exchange of \
                 a terminal this worker started",
            ));
        }
        let pinned = state.pinned_table(application_instance_id, plugin_id)?;
        // The identifier is minted here, inside the admission, rather than taken from the caller.
        // An identifier a caller chose could be one this host already used, and a response on the
        // new connection would then correlate to a resource the old one recorded.
        let connection = state.mint_connection();
        state.gateway.open_native(
            connection,
            application_instance_id,
            process.clone(),
            pinned.table,
            pinned.rich,
            installed_protocol_version,
        )?;
        if let Some(reading) = pinned.reading {
            state.gateway.read_with(connection, reading);
        }
        state.connection_packages.insert(connection, pinned.package);
        // A request an earlier connection left unanswered was carried by a server that went with
        // it.
        if let Some(instance) = state.instances.get_mut(&application_instance_id) {
            instance.stream.new_connection();
        }
        state.renew_gateway_evidence(application_instance_id, kr_ipc::now_ms());
        Ok(connection)
    }

    /// Opens a connection for a rich client or a component.
    ///
    /// No shipped path opens a rich-client or component gateway connection. This opening exists so
    /// that the refusal of the native forwarding path to those two origins is tested. It is visible
    /// to this crate's own tests, and to the integration suites through the `testing` feature. No
    /// shipped build compiles it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Table`] when the pinned tables do not qualify,
    /// [`BrokerError::PermissionDenied`] when no table is pinned for the package, and
    /// [`BrokerError::InvalidArgument`] when the caller asks for the native origin here.
    #[cfg(any(test, feature = "testing"))]
    pub fn open_connection(
        &self,
        application_instance_id: ApplicationInstanceId,
        origin: ConnectionOrigin,
        plugin_id: &PluginId,
        installed_protocol_version: &str,
    ) -> Result<GatewayConnectionId> {
        let mut state = self.state();
        let pinned = state.pinned_table(application_instance_id, plugin_id)?;
        let connection = state.mint_connection();
        state.gateway.open(
            connection,
            application_instance_id,
            origin,
            pinned.table,
            pinned.rich,
            installed_protocol_version,
        )?;
        state.connection_packages.insert(connection, pinned.package);
        Ok(connection)
    }

    /// Returns one gateway connection as the broker holds it.
    #[must_use]
    pub fn connection(&self, connection: GatewayConnectionId) -> Option<Connection> {
        self.state().gateway.connection(connection).cloned()
    }

    /// Reads which request one response frame correlates to, and checks it is a response.
    ///
    /// Nothing is recorded and nothing is resolved. A transport asks this so it can tell a reply
    /// to one of its own requests from the upstream's answer to a request of the upstream's,
    /// which are two different frames that can carry the same raw identifier.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the frame is a request, is not a readable
    /// response, or carries no correlation identifier.
    pub fn correlate_response(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
    ) -> Result<DownstreamRequestId> {
        self.state().gateway.correlate_response(connection, frame)
    }

    /// Records the upstream answering or withdrawing a request of its own.
    ///
    /// This is the acknowledgement half, kept separate from the native writer's own answer. A
    /// frame that resolves nothing is not an error the connection ends over: an upstream may
    /// answer something this host never recorded.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the frame carries no correlation identifier.
    pub fn upstream_response(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
    ) -> Result<Option<PendingResource>> {
        let mut state = self.state();
        let request = state.gateway.correlate_response(connection, frame)?;
        if state.arbitration.by_request(&request).is_none() {
            return Ok(None);
        }
        let transition = state.arbitration.plan_upstream_resolved(&request)?;
        state
            .commit_transition(
                transition,
                now,
                crate::broker::ledger::TransitionCause::Upstream,
                None,
                OnStoreFault::CarryOn,
            )
            .map(Some)
    }

    /// Ends one gateway connection, which nothing will reopen.
    ///
    /// A connection that ends is its upstream's end for this host: no entry reopens a closed
    /// connection, and a terminal that loses its connection exits rather than reconnecting. So
    /// what the connection left unresolved is settled as a reconciliation with an upstream that
    /// holds nothing settles it, and not left pending for a reconnect that cannot come: a request
    /// no answer went for is cancelled, and one an answer went for and nothing confirmed is
    /// uncertain and is never asked again. It is settled while the connection is still an
    /// observer of its instance, so its own subscription is told, and then the connection goes.
    /// The ledger keeps every record; what settled is final now that nothing can name it on a
    /// connection that has gone, and is forgotten from the live map.
    ///
    /// A settlement the store cannot record is kept as a transition of the gap, as native
    /// traffic's is, so a fenced broker ends a connection too. A recovery that owed this
    /// connection a reconciliation is told it has none to wait for, once every transition
    /// committed; one that did not is retried by the recovery's own pass. An identifier no
    /// declarative connection holds, such as a channel's, changes nothing here.
    pub fn close_connection(&self, connection: GatewayConnectionId) {
        let mut state = self.state();
        let Some(held) = state.gateway.connection(connection).cloned() else {
            return;
        };
        // An instance served while its connection stood was served up to this moment: the mark
        // moves before the connection goes, since production closes it before the instance ends.
        state.mark_words_served_where_qualified(held.application_instance_id, kr_ipc::now_ms());
        let scope = ReconcileScope {
            application_instance_id: held.application_instance_id,
            connection,
        };
        let (_, settled) = state.settle_ended(scope, kr_ipc::now_ms());
        state.gateway.close(connection);
        state.connection_dispatch.remove(&connection);
        // What the connection's own evidence said ends with it.
        if held.reading.is_some() {
            state.withdraw_gateway_evidence(held.application_instance_id, kr_ipc::now_ms());
        }
        // What it settled, here or before, is final now that nothing can name it on a connection
        // that has gone.
        state.forget_resolved();
        if settled.is_ok() && state.volatile.mode() == kr_protocol::gateway::GatewayMode::Recovering
        {
            state
                .volatile
                .reconciled(held.application_instance_id, connection);
        }
    }

    /// Admits one rich invocation against the closed method table.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Rich`] for a method with no entry or one this build does not
    /// support, and [`BrokerError::RichWorkFenced`] while rich work is fenced.
    pub fn admit_rich(
        &self,
        connection: GatewayConnectionId,
        method: &UpstreamMethod,
        upstream_request_id: UpstreamRequestId,
    ) -> Result<RichInvocation> {
        let mut state = self.state();
        if let Err(error) = state.volatile.require_rich_work() {
            state.volatile.note_fenced();
            return Err(error);
        }
        state
            .gateway
            .admit_rich(connection, method, upstream_request_id)
    }

    /// Builds the reverse request the upstream asked for, with the site it runs at.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] or [`BrokerError::PermissionDenied`] as the
    /// connection requires.
    pub fn reverse_request(
        &self,
        connection: GatewayConnectionId,
        upstream_request_id: UpstreamRequestId,
        operation: kr_protocol::gateway::ReverseOperation,
        environment_id: kr_protocol::ids::EnvironmentId,
        os_user: &str,
    ) -> Result<ReverseRequest> {
        self.state().gateway.reverse_request(
            connection,
            upstream_request_id,
            operation,
            environment_id,
            os_user,
        )
    }

    /// Returns this broker's one registry of observers.
    ///
    /// Section 12 fans resolutions out to every authorised observer, and section 24 makes the
    /// state transition and the event one contract. Both hold only if there is one registry and
    /// every transition goes through it, so a gateway asks for this rather than supplying one of
    /// its own: a resolution a rich client caused and one the person caused in the terminal reach
    /// the same watchers, and a second gateway joins them rather than replacing them.
    #[must_use]
    pub fn observatory(&self) -> crate::broker::duplex::Observatory {
        self.state().watchers.clone()
    }

    /// Reads one bounded page of the transitions this broker recorded after one cursor.
    ///
    /// This is the outbox a consumer replays from after it has been away, and what it returns says
    /// three things beyond the events themselves.
    ///
    /// * **Where the cursor belongs.** A cursor names the generation its numbers came from. One
    ///   that names an earlier generation is not comparable with this stream's numbers, so the
    ///   page is read from the start of the stream and marked `reset`: the consumer discards what
    ///   it held rather than continuing a count that means something else now.
    /// * **What cannot be recovered.** A transition announced while the journal was faulted was
    ///   never written, so no read can return it. When one of those falls after the cursor the
    ///   page is marked `gap`, and the consumer tells its views to resynchronise rather than
    ///   presenting a history with a hole in it.
    /// * **Where to continue.** The page ends at `cursor`, and `more` says whether the backlog
    ///   continues. The broker's lock is taken for one page and given back, so a consumer that is
    ///   far behind does not hold every other caller behind its own read.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the records cannot be read.
    pub fn replay_after(&self, cursor: ReplayCursor) -> Result<TransitionReplay> {
        let state = self.state();
        let generation = state.stream_generation;
        let reset = cursor.generation != generation;
        let from = if reset { 0 } else { cursor.sequence };
        let page = state
            .ledger
            .events_after(from, MAX_REPLAY_EVENTS, MAX_REPLAY_BYTES)?;
        // An announcement the journal could not take spends a number that no read returns. The
        // highest of those is enough to answer the only question a consumer asks: was anything
        // after my cursor lost for good, and is it what I have already reported?
        let lost_through = (state.unrecorded_after > from).then_some(state.unrecorded_after);
        let sequence = page.events.last().map_or(from, |event| event.sequence);
        Ok(TransitionReplay {
            events: page.events,
            cursor: ReplayCursor {
                generation,
                sequence,
            },
            reset,
            lost_through,
            more: page.more,
        })
    }

    /// Returns where a consumer that has seen nothing of this broker's stream starts.
    #[must_use]
    pub fn stream_start(&self) -> ReplayCursor {
        ReplayCursor {
            generation: self.state().stream_generation,
            sequence: 0,
        }
    }

    /// Returns the generation of this broker's stream, advanced on every restart.
    #[must_use]
    pub fn stream_generation(&self) -> u64 {
        self.state().stream_generation
    }

    /// Returns the resources this broker still holds, as a consumer installs them.
    ///
    /// This is what a view that lost its place restores from. It is taken under the broker's own
    /// lock with the cursor it is current at, so the two agree: every transition this broker had
    /// committed when the snapshot was taken is in the state it describes, and every one after it
    /// carries a sequence above the cursor. A view that installs this and then ignores the events
    /// it has already accounted for has the whole stream and no duplicates.
    ///
    /// It is the whole state and not a page of it because the state has to be one state. How many
    /// resources a host arbitrates is decided by its upstreams, so what this returns does not fit
    /// one control frame and is delivered in pages; the pages are cut from one copy of this,
    /// taken once here, rather than from the live arbitration, which moves between them.
    #[must_use]
    pub fn resource_snapshot(&self) -> ResourceSnapshot {
        let state = self.state();
        ResourceSnapshot {
            cursor: ReplayCursor {
                generation: state.stream_generation,
                // The position of the last event this broker announced. `next_event` is the
                // position the next one will take.
                sequence: state.next_event.saturating_sub(1),
            },
            resources: state
                .arbitration
                .iter()
                .map(|pending| pending.resource.clone())
                .collect(),
        }
    }

    /// Returns every connection that observes one instance, so a resolution is fanned out to all
    /// of them.
    #[must_use]
    pub fn observers(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Vec<GatewayConnectionId> {
        self.state()
            .gateway
            .observers(application_instance_id)
            .collect()
    }

    /// Returns true when this broker serves the named session.
    #[must_use]
    pub fn serves_session(&self, session_id: SessionId) -> bool {
        self.state().session_id == session_id
    }

    /// Returns the session this broker serves.
    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.state().session_id
    }

    // -- observed history ---------------------------------------------------------------------

    /// Removes the semantic history every instance retains, as enabling privacy mode does, and says
    /// how much that was.
    pub fn discard_semantic_history(&self) -> crate::broker::semantic::Discarded {
        let mut state = self.state();
        let mut discarded = crate::broker::semantic::Discarded::default();
        for instance in state.instances.values_mut() {
            let removed = instance.semantic.discard();
            discarded.entries += removed.entries;
            discarded.bytes += removed.bytes;
        }
        discarded
    }

    /// Records one observed semantic entry and returns its cursor.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance, and
    /// [`BrokerError::ResourceUnavailable`] when its history has given every entry number it has.
    pub fn observe(
        &self,
        application_instance_id: ApplicationInstanceId,
        kind: HistoryKind,
        text: &str,
        now: TimestampMs,
    ) -> Result<StreamCursor> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let under = instance.observed_under();
        instance
            .semantic
            .append(kind, text, now, under)
            .map_err(BrokerError::from)
    }

    /// Replays what a reader has not consumed, through the actor's own history filter, in a
    /// part whose entries encode to at most `max_bytes` ([`SemanticLog::replay`]).
    ///
    /// A reader's replay is not a part of a snapshot, so nothing is carried before it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance, and
    /// [`BrokerError::InvalidArgument`] when an entry does not fit a part of its own even with no
    /// text.
    pub fn replay(
        &self,
        application_instance_id: ApplicationInstanceId,
        from: Option<StreamCursor>,
        filter: &dyn crate::broker::semantic::HistoryFilter,
        max_bytes: u64,
    ) -> Result<crate::broker::semantic::Replay> {
        self.replay_part(
            application_instance_id,
            from,
            filter,
            max_bytes,
            crate::broker::semantic::SnapshotCarried::NOTHING,
        )
    }

    /// Replays one part of a snapshot whose earlier parts carried `carried`
    /// ([`SemanticLog::replay`]).
    ///
    /// # Errors
    ///
    /// Returns what [`Broker::replay`] does.
    pub(crate) fn replay_part(
        &self,
        application_instance_id: ApplicationInstanceId,
        from: Option<StreamCursor>,
        filter: &dyn crate::broker::semantic::HistoryFilter,
        max_bytes: u64,
        carried: crate::broker::semantic::SnapshotCarried,
    ) -> Result<crate::broker::semantic::Replay> {
        let state = self.state();
        let instance = state
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance
            .semantic
            .replay(from, filter, max_bytes, carried)
            .map_err(|uncarried| BrokerError::InvalidArgument(uncarried.to_string()))
    }

    /// Sets message completions for tests. Never put terminal commands in `Instance::commands`.
    /// Older clients would send them as messages. Remove both when those clients retire.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such instance.
    pub fn set_commands(
        &self,
        application_instance_id: ApplicationInstanceId,
        commands: Vec<kr_protocol::agent::AgentCommand>,
    ) -> Result<()> {
        let mut state = self.state();
        let instance = state
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        instance.commands = commands;
        Ok(())
    }

    /// Returns the commands one instance advertises.
    #[must_use]
    pub fn commands(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Vec<kr_protocol::agent::AgentCommand> {
        self.state()
            .instances
            .get(&application_instance_id)
            .map(|instance| instance.commands.clone())
            .unwrap_or_default()
    }

    // -- registered actions -------------------------------------------------------------------

    /// Registers the actions one package declared, as its manifest declares them.
    ///
    /// A registration takes the package's declarations and nothing else, so every registered
    /// action's grant, effect, capability, operation and decision parameter are what its declared
    /// class and implementation derive ([`RegisteredAction::from_declaration`]). What an action
    /// is called, or labelled, does not enter into it. The registered set replaces what the
    /// binding held.
    ///
    /// A declaration this host does not register as an invocable action (decoding, which is a
    /// grant; terminal input, which is the input lease's; an answer a component would prepare) is
    /// left out, and returned with the reason, which names it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn register_actions<'a>(
        &self,
        binding_id: BrokerBindingId,
        declarations: impl IntoIterator<Item = &'a kr_plugin_sdk::effect::ActionDeclaration>,
    ) -> Result<Vec<BrokerError>> {
        let mut registered = BTreeMap::new();
        let mut refused = Vec::new();
        for declaration in declarations {
            match RegisteredAction::from_declaration(declaration) {
                Ok(action) => {
                    registered.insert(action.name.clone(), action);
                }
                Err(refusal) => refused.push(refusal),
            }
        }
        let mut state = self.state();
        let binding = state
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        binding.actions = registered;
        Ok(refused)
    }

    /// Returns the binding one package holds against one instance.
    ///
    /// A package may be bound to several instances, and an action names the instance it acts on,
    /// so the pair is what identifies the binding rather than the package alone.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when no binding of that package is bound to that
    /// instance.
    pub fn binding_for(
        &self,
        plugin_id: &PluginId,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<BrokerBindingId> {
        self.state()
            .bindings
            .values()
            .find(|binding| {
                &binding.plugin_id == plugin_id
                    && binding.application_instance_id == application_instance_id
            })
            .map(|binding| binding.binding_id)
            .ok_or_else(|| {
                BrokerError::unknown(format!(
                    "{plugin_id} is not bound to {application_instance_id}"
                ))
            })
    }

    /// Returns one registered action.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn registered_action(
        &self,
        binding_id: BrokerBindingId,
        action: &ActionName,
    ) -> Result<Option<RegisteredAction>> {
        let state = self.state();
        let binding = state
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        Ok(binding.actions.get(action).cloned())
    }

    /// Mints the next gateway connection identifier.
    ///
    /// Downstream request identifiers are namespaced by it, so two connections that both start at
    /// one are two different sets of pending resources.
    pub fn next_connection(&self) -> GatewayConnectionId {
        self.state().mint_connection()
    }

    /// Builds a namespaced downstream identifier.
    #[must_use]
    pub fn downstream(
        connection: GatewayConnectionId,
        upstream: UpstreamRequestId,
    ) -> DownstreamRequestId {
        DownstreamRequestId::new(connection, upstream)
    }
}

impl BrokerState {
    fn binding_state_with_fence(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<AgentBindingState> {
        let mut binding = self
            .instances
            .get(&application_instance_id)
            .map(Instance::state)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        // The fence is the gateway's, not any one instance's: while it is up the host refuses every
        // rich mutation, so a client that reads the binding is told the same, in the fence's own
        // words, and offers nothing the host will refuse. A reason the instance holds for itself is
        // the more particular one and is kept here, though a refusal names the fence first.
        if binding.suspension_reason.0.is_none()
            && let Err(BrokerError::RichWorkFenced { detail }) = self.volatile.require_rich_work()
        {
            binding.rich_mutations_suspended = true;
            binding.suspension_reason = Nullable::some(detail);
        }
        Ok(binding)
    }

    /// Settles the host's claims of an instance that has left this broker: dropped at once where
    /// no server ran against its conversations or the server's retirement found nothing it started
    /// running, kept until the server's retirement is over otherwise, and kept for good where it
    /// left something running or could not tell.
    fn hold_until_retired(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        server: ServerOf,
        claims: Vec<crate::broker::host_claims::HostClaim>,
    ) {
        if claims.is_empty() {
            return;
        }
        match server {
            ServerOf::None | ServerOf::Retired(server::Emptiness::Empty) => drop(claims),
            ServerOf::Retired(server::Emptiness::Nonempty | server::Emptiness::Unknown) => {
                self.stranded.extend(claims);
            }
            ServerOf::Running(server) => self.retiring.push(RetiringServer {
                instance: application_instance_id,
                server: Some(server),
                claims,
            }),
            ServerOf::Starting => self.retiring.push(RetiringServer {
                instance: application_instance_id,
                server: None,
                claims,
            }),
        }
    }

    /// Advances one instance's binding revision, under the lock the caller already holds.
    ///
    /// See [`Broker::advance_binding`]: this is its whole body, here so that a decision that reads
    /// the binding and then moves it is one operation under one lock.
    fn advance_binding(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        thread_id: Option<AgentThreadId>,
        now: TimestampMs,
    ) -> Result<AgentBindingRevision> {
        let privacy = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?
            .semantic
            .privacy_mark();
        self.advance_binding_marked(application_instance_id, thread_id, now, privacy)
    }

    /// A delayed report can move the binding, but cannot record the dropped turn under
    /// a newer privacy mark.
    fn advance_binding_marked(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        thread_id: Option<AgentThreadId>,
        now: TimestampMs,
        privacy: observation::PrivacyMark,
    ) -> Result<AgentBindingRevision> {
        if !self.instances.contains_key(&application_instance_id) {
            return Err(unknown_instance(application_instance_id));
        }
        // The conversation moves first, because it is the check that can refuse. Advancing a
        // revision and then finding the conversation taken would leave the instance at a revision
        // whose thread it does not own.
        if let Some(thread) = thread_id.as_ref() {
            self.profiles
                .select_conversation(application_instance_id, thread.as_str())?;
        } else {
            self.profiles.leave_conversation(application_instance_id);
        }
        let instance = self
            .instances
            .get_mut(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        // A turn still running belonged to the owner the binding is leaving, so it is recorded as
        // dropped under the revision it ran in, before that revision is left.
        if let Some(turn) = instance.turn_id.clone() {
            // Both the report and the turn must be current. Keep a stale report's mark
            // even when the turn it drops started after privacy mode ended.
            let mark = if instance.semantic.privacy_mark() == privacy {
                instance.turn_marks.of(&turn).unwrap_or(privacy)
            } else {
                privacy
            };
            let under = instance.observed_under();
            let _ = instance.semantic.append_reported(
                HistoryKind::TurnDropped,
                turn.as_str(),
                now,
                under,
                mark,
            );
        }
        instance.binding_revision =
            AgentBindingRevision::new(instance.binding_revision.get().saturating_add(1));
        if thread_id.is_some() {
            instance.thread_mark = privacy;
        }
        instance.thread_id = thread_id;
        instance.turn_id = None;
        // The marks were taken under the binding that ends here.
        instance.turn_marks.clear();
        instance.advance_generation();
        let revision = instance.binding_revision;
        // What a component is told about its bound execution has changed.
        self.component_changes.notify_one();
        self.application_changed();
        self.tokens.withdraw(application_instance_id);
        self.capabilities.invalidate_instance(
            application_instance_id,
            InstanceInvalidation::BindingChanged,
            "the upstream owner or selected thread changed",
            now,
        );
        // What a gateway connection's tables let a client do is true of the new binding as it was
        // of the old, so its evidence is written again at once.
        self.renew_gateway_evidence(application_instance_id, now);
        Ok(revision)
    }

    /// Applies the session's journal condition before a decision is taken under this lock.
    ///
    /// The condition only ever raises the fence here. Lowering it is recovery's, which commits
    /// the gap first and reconciles every upstream that owes it before rich work returns.
    ///
    /// A fault is applied even when the journal has already recovered from it. Whatever this
    /// broker carried in the meantime went unrecorded, and a recovery that commits no gap and
    /// reconciles nothing would leave the ledger reading as continuous across it. A fault that
    /// opens while a recovery is running sends that recovery back to the fence the same way,
    /// seen or not.
    fn follow_health(&mut self, now: TimestampMs) {
        let opened = self.health.faults_opened();
        let missed = opened != self.faults_applied;
        self.faults_applied = opened;
        let faulted = !self.health.is_healthy();
        let fenced = self.volatile.mode() == kr_protocol::gateway::GatewayMode::NativeOnlyVolatile;
        if !missed && (!faulted || fenced) {
            return;
        }
        let reason = self.health.condition().fault().map_or_else(
            || "the journal failed and recovered before this broker decided anything".to_owned(),
            |fault| fault.detail.clone(),
        );
        self.fence(&reason, now);
    }

    /// Reconciles every connection a recovery owes, and finishes the recovery when none is left.
    /// See [`Broker::reconcile_owed`].
    fn reconcile_owed_in(&mut self, now: TimestampMs) -> Option<VolatileTransition> {
        for (application_instance_id, connection) in self.volatile.owed() {
            let scope = ReconcileScope {
                application_instance_id,
                connection,
            };
            if !self.gateway.contains(connection) {
                // Nobody can reopen it, so its upstream holds nothing. A store that is busy
                // leaves the entry owed, and a later pass starts again; one that faults raises the
                // fence, and the recovery that commits the gap again owes it afresh.
                if self.reconcile_in(scope, &[], now).is_err() {
                    return None;
                }
                self.volatile
                    .reconciled(application_instance_id, connection);
                continue;
            }
            let of_scope = |pending: &&Pending| {
                pending.resource.application_instance_id == application_instance_id
                    && pending.resource.request.connection == connection
                    && !pending.resource.state.is_terminal()
            };
            let in_flight = self.arbitration.iter().filter(of_scope).any(|pending| {
                matches!(
                    pending.transmitter,
                    Some(Transmitter::Native | Transmitter::Host | Transmitter::Rich(_))
                )
            });
            if in_flight {
                continue;
            }
            let still_open: Vec<DownstreamRequestId> = self
                .arbitration
                .iter()
                .filter(of_scope)
                .map(|pending| pending.resource.request.clone())
                .collect();
            if self.reconcile_in(scope, &still_open, now).is_err() {
                // The store failed again, which raised the fence, or another connection held it;
                // a later pass starts again.
                return None;
            }
            self.volatile
                .reconciled(application_instance_id, connection);
        }
        if !self.volatile.owed().is_empty() {
            return None;
        }
        self.finish_recovery(now).ok()
    }

    /// Verifies a decoder's interpretation under the lock the caller holds. See
    /// [`Broker::interpret`].
    fn interpret_in(
        &mut self,
        binding_id: BrokerBindingId,
        resource_id: PendingResourceId,
        projection: DecodedProjection,
        deadline_ms: Option<TimestampMs>,
        now: TimestampMs,
    ) -> Result<PendingResource> {
        // Interpreting a request into something a person answers is rich work. While the journal
        // is faulted the native forwarding path continues and this does not.
        self.volatile.require_rich_work()?;
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        if !binding.grants.holds(BrokerGrant::ApprovalInterpreter) {
            return Err(BrokerError::Grant(
                kr_protocol::broker::GrantError::NotHeld {
                    grant: BrokerGrant::ApprovalInterpreter,
                },
            ));
        }
        if let Some(reason) = binding.rich_disabled.as_ref() {
            return Err(BrokerError::binding_disabled(reason));
        }
        let pending = self.resource(resource_id)?;
        if pending.state != PendingState::Pending {
            return Err(BrokerError::Arbitration(
                kr_protocol::gateway::ArbitrationError::AlreadyResolved {
                    state: pending.state,
                },
            ));
        }
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        if binding.application_instance_id != pending.application_instance_id {
            return Err(BrokerError::denied(format!(
                "binding {binding_id} is not bound to {}",
                pending.application_instance_id
            )));
        }
        if !binding.may_decode(&pending.method) {
            return Err(BrokerError::denied(format!(
                "this binding is not trusted to decode {}",
                pending.method
            )));
        }
        let trust = binding
            .trust
            .as_ref()
            .ok_or_else(|| BrokerError::denied("this binding holds no decoding trust"))?;
        trust.check_projection(&projection)?;
        let package = binding.package();
        let application_instance_id = pending.application_instance_id;

        // The frame is the one *this request* was recorded from. A caller naming any other would
        // put one request's bytes in another's ledger row, so it does not get to name one.
        let handle = self
            .arbitration
            .source_of(resource_id)
            .cloned()
            .ok_or_else(|| BrokerError::PreconditionFailed {
                detail: format!("{resource_id} was not recorded from a source event of its own"),
            })?;
        let handle = &handle;
        let instance = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let held = instance
            .frames
            .get(handle)
            .ok_or_else(|| BrokerError::PreconditionFailed {
                detail: format!(
                    "source event {handle} has already been consumed, so {resource_id} has already \
                     been interpreted"
                ),
            })?;
        // The request is the package's whose table recorded it. Another package's decoder, or
        // this package's at other bytes, reads it with a meaning the recording table never gave
        // it, however that decoder is trusted.
        match held.recorder.as_ref() {
            Some(recorder) if *recorder == package => {}
            Some(recorder) => {
                return Err(BrokerError::denied(format!(
                    "{resource_id} is a request of {}, and binding {binding_id} runs {}",
                    recorder.name(),
                    package.beside(recorder)
                )));
            }
            None => {
                return Err(BrokerError::denied(format!(
                    "{resource_id} was recorded by no connection of an installed package, so no \
                     decoder gives it a meaning"
                )));
            }
        }
        let frame = held.frame.clone();
        if frame.generation != instance.source_generation {
            return Err(BrokerError::PreconditionFailed {
                detail: format!(
                    "source event {handle} is from generation {} and the binding is at {}",
                    frame.generation, instance.source_generation
                ),
            });
        }
        // Section 11 requires the ledger to retain the original source, and a partial copy is not
        // the original. A request too large to keep whole is not turned into an approval: it is
        // still forwarded opaquely on the native path, which depends on nothing this host stores.
        if frame.bytes().len() > MAX_RETAINED_SOURCE_BYTES {
            return Err(BrokerError::UnsupportedCapability {
                detail: format!(
                    "source event {handle} is {} bytes and an approval's original source is \
                     retained whole up to {MAX_RETAINED_SOURCE_BYTES}",
                    frame.bytes().len()
                ),
            });
        }

        let entry = DecoderLedgerEntry {
            binding_id,
            plugin_id: package.plugin_id,
            publisher_id: package.publisher_id,
            package_digest: package.package_digest,
            method: pending.method.clone(),
            upstream_request_id: pending.request.upstream.clone(),
            source_generation: frame.generation,
            source_digest: frame.digest,
            source_bytes: Bytes::from(frame.bytes().to_vec()),
            projection,
            deadline_ms: Nullable::from(deadline_ms),
            decoded_at: now,
        };
        let interpreted = PendingResource {
            kind: PendingKind::Approval,
            deadline_ms: Nullable::from(deadline_ms),
            interpretation_verified: true,
            ..pending
        };
        // A recorded request becoming an answerable approval is a durable change of that resource,
        // so its own event goes in the same transaction as the change.
        let event = self.next_transition_event(
            &interpreted,
            now,
            crate::broker::ledger::TransitionCause::Interpreted,
            None,
        );
        let admitted = self.stored(now, "an interpretation", |ledger| {
            ledger.admit_resource(handle, binding_id, &entry, &interpreted, now, &event)
        })?;
        if !admitted {
            return Err(BrokerError::PreconditionFailed {
                detail: format!("source event {handle} has already produced an interpretation"),
            });
        }
        self.remember(&event);
        self.publish(&interpreted, &event);
        self.arbitration
            .set_interpretation(resource_id, interpreted.clone(), binding_id)?;
        if let Some(instance) = self.instances.get_mut(&application_instance_id) {
            instance.release(handle);
        }
        Ok(interpreted)
    }

    /// Runs writes made under this lock during a recovery, taking the store's lock without waiting.
    ///
    /// A recovery that is finishing takes this lock for its reconciliation and its final
    /// accounting, because they are one decision with leaving the fence. What it must not do is
    /// hold native arbitration behind another connection's write: a store another connection is
    /// writing refuses these writes at once, and the recovery tries again on a later pass.
    ///
    /// The connection waits again afterwards on every path, a panic included: this lock is taken
    /// again after one, and native work must not inherit a connection that reads a busy store as
    /// "not now".
    fn promptly<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.ledger.set_prompt(true)?;
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(self)));
        let restored = self.ledger.set_prompt(false);
        let done = match done {
            Ok(done) => done,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        let done = done?;
        restored?;
        Ok(done)
    }

    /// What the store said when it failed, as a parenthesis for a refusal to carry, or nothing
    /// when the journal's condition no longer holds the fault.
    ///
    /// A person who meets a refusal is told which failure the host is waiting to recover from.
    fn fault_said(&self) -> String {
        self.health
            .condition()
            .fault()
            .map_or_else(String::new, |fault| {
                format!(" ({}: {})", fault.kind.as_str(), fault.detail)
            })
    }

    /// Refuses a recovery that cannot begin now.
    ///
    /// The journal writes its own gap before it calls itself healthy, and the broker's recovery is
    /// its half of the same one: a store the condition still calls faulted is not one this commit
    /// may speak for. And only a fenced gateway has a gap to commit.
    fn may_recover(&self) -> Result<()> {
        if !self.health.is_healthy() {
            return Err(BrokerError::RichWorkFenced {
                detail: "the journal has not recovered, so the broker's gap is not committed yet"
                    .to_owned(),
            });
        }
        let mode = self.volatile.mode();
        if mode != kr_protocol::gateway::GatewayMode::NativeOnlyVolatile {
            return Err(BrokerError::invalid(format!(
                "the gateway is {mode}, and a recovery begins from {}",
                kr_protocol::gateway::GatewayMode::NativeOnlyVolatile
            )));
        }
        Ok(())
    }

    /// Raises the fence, in memory and at once, from whichever mode this broker is in.
    ///
    /// Section 11's `native_only_volatile`: undispatched rich work is fenced, every unresolved
    /// resource is marked volatile, the identifiers already claimed or dispatched are carried, and
    /// the gap opens. Nothing is written, so nothing native that takes this lock afterwards waits on
    /// the store that failed; the gap is written when the store recovers, by the recovery that
    /// commits it. A recovery the store fails under falls back, and reopens the gap it was closing.
    fn fence(&mut self, reason: &str, now: TimestampMs) {
        match self.volatile.mode() {
            kr_protocol::gateway::GatewayMode::NativeOnlyVolatile => return,
            kr_protocol::gateway::GatewayMode::Normal
            | kr_protocol::gateway::GatewayMode::Recovering => {}
        }
        let (carried, _) = self.arbitration.enter_volatile();
        self.volatile.raise(reason, carried, now);
    }

    /// Runs one ledger write that does not proceed without its record.
    ///
    /// While the fence is up it is refused before the store is reached: the store is what failed,
    /// and a write attempted under this lock would hold native arbitration behind it. Otherwise
    /// the write runs, and a store that fails under it raises the fence at once; the failure is
    /// still returned. Writes that carry on without their record are
    /// [`BrokerState::commit_transition`]'s.
    fn stored<T>(
        &mut self,
        now: TimestampMs,
        what: &str,
        write: impl FnOnce(&mut Ledger) -> Result<T>,
    ) -> Result<T> {
        if !self.volatile.writes_are_durable() {
            return Err(BrokerError::LedgerUnavailable {
                detail: format!(
                    "the journal is faulted{}, so {what} waits for the recovery that can write it \
                     down",
                    self.fault_said()
                ),
            });
        }
        let written = write(&mut self.ledger);
        if let Err(BrokerError::StoreFault { detail }) = &written {
            let detail = detail.clone();
            self.fence(&detail, now);
        }
        written
    }

    /// Writes the gap's final accounting and returns rich work, once nothing is owed.
    ///
    /// The accounting is written before the fence is lifted. A gap whose final counts were never
    /// recorded is one nobody can read afterwards to see what the fault cost, and a store that
    /// fails under it falls back to the fence rather than lifting it over an unwritten record.
    fn finish_recovery(&mut self, now: TimestampMs) -> Result<VolatileTransition> {
        if let Some(row) = self.volatile.row() {
            let gap = self.volatile.gap().cloned();
            if let Some(gap) = gap.as_ref() {
                self.stored(now, "the gap's final accounting", |ledger| {
                    ledger.commit_gap(row, gap)
                })?;
            }
            self.stored(now, "the end of the recovery", |ledger| {
                ledger.finish_recovery(row)
            })?;
        }
        let finished = self.volatile.finish_recovery()?;
        // Under the lock the fence was lifted under, before any rich work is admitted: the rows
        // owed are written, and every live binding is brought to the admissions held, which is
        // where a change the store could not record while it was faulted takes effect.
        self.settle_owed_rows(now);
        self.reinstall(now);
        Ok(finished)
    }

    /// Ends an instance under this lock, with what it holds. See [`Broker::end`]. Returns true when
    /// an instance was registered under the identifier.
    pub(super) fn end_instance(&mut self, application_instance_id: ApplicationInstanceId) -> bool {
        // An instance that was served when it ended renews the moment of service: the words it
        // was served for belong to the history up to this moment.
        let served = self.words_route_of(application_instance_id).is_some();
        let Some(ended) = self.instances.remove(&application_instance_id) else {
            return false;
        };
        if served {
            self.mark_words_served(kr_ipc::now_ms());
        }
        #[cfg(feature = "testing")]
        crate::plugin_link_trace::instance_ended(application_instance_id);
        let server = ServerOf::of(&ended);
        if let Some(agent) = ended.process {
            release_agent_job(&self.instances, &agent.process);
        }
        self.tokens.withdraw(application_instance_id);
        let claims = self.profiles.release(application_instance_id);
        self.hold_until_retired(application_instance_id, server, claims);
        self.capabilities.forget(application_instance_id);
        self.forget_instance(application_instance_id, kr_ipc::now_ms());
        self.application_changed();
        true
    }

    /// Refuses an identifier another path already holds.
    ///
    /// Registered, held by a launch that has not finished, reserved by a profile or recorded by an
    /// adoption: whichever path holds it owns it until that path gives it back, and nothing else
    /// may take it, so nothing else can later remove what that path owns. Every map is read here,
    /// under the one lock the acquisition that follows takes.
    fn check_unheld(&self, application_instance_id: ApplicationInstanceId) -> Result<()> {
        if self.launches.contains_key(&application_instance_id) {
            return Err(BrokerError::invalid(format!(
                "{application_instance_id} is held by a launch that has not finished, and only \
                 that launch may register it"
            )));
        }
        if self.instances.contains_key(&application_instance_id) {
            return Err(BrokerError::invalid(format!(
                "{application_instance_id} is already registered, and one identifier names one \
                 instance"
            )));
        }
        if self.profiles.holds(application_instance_id) {
            return Err(BrokerError::invalid(format!(
                "{application_instance_id} is held by a launch or an adoption, and only that one \
                 may register it"
            )));
        }
        Ok(())
    }

    /// Keeps one new instance, whose identifier the caller has established is its own to take.
    fn insert_instance(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        mode: IntegrationMode,
        profile_id: Option<LaunchProfileId>,
        process: Option<ManagedProcess>,
        semantic: crate::broker::semantic::SemanticLog,
    ) {
        self.instances.insert(
            application_instance_id,
            Instance {
                application_instance_id,
                process,
                backend: None,
                server_starting: false,
                server_retired: None,
                observed: None,
                binding_revision: AgentBindingRevision::new(1),
                source_generation: SourceGeneration::new(1),
                thread_id: None,
                thread_mark: observation::PrivacyMark::default(),
                turn_id: None,
                turn_marks: stream::TurnMarks::default(),
                mode,
                profile_id,
                rich_suspension: None,
                thread_unread: None,
                stream: stream::StreamState::default(),
                dispatch: None,
                semantic,
                commands: Vec::new(),
                frames: BTreeMap::new(),
                frame_order: std::collections::VecDeque::new(),
                frame_bytes: 0,
                bridge: crate::broker::bridge::BridgeThreads::default(),
                host_files: None,
            },
        );
    }

    /// Returns the package one connection identifier belongs to: an open channel's own, or the
    /// one held for the identifier since its connection opened or recorded its first request.
    fn connection_package(&self, connection: GatewayConnectionId) -> Option<PackageIdentity> {
        if let Some(channel) = self.gateway.channel(connection) {
            return Some(PackageIdentity {
                plugin_id: channel.plugin_id.clone(),
                publisher_id: channel.publisher_id.clone(),
                package_digest: channel.package_digest,
            });
        }
        self.connection_packages.get(&connection).cloned()
    }

    /// Returns the package each connection of these records belongs to, for the recovery that
    /// commits them: a connection whose first request was recorded inside the gap has its package
    /// written with it.
    fn packages_of(
        &self,
        records: &[(PendingResource, Option<BrokerBindingId>, bool)],
    ) -> Vec<(GatewayConnectionId, ApplicationInstanceId, PackageIdentity)> {
        let mut packages: BTreeMap<GatewayConnectionId, (ApplicationInstanceId, PackageIdentity)> =
            BTreeMap::new();
        for (resource, _, _) in records {
            let connection = resource.request.connection;
            if let Some(package) = self.connection_package(connection) {
                packages
                    .entry(connection)
                    .or_insert((resource.application_instance_id, package));
            }
        }
        packages
            .into_iter()
            .map(|(connection, (instance, package))| (connection, instance, package))
            .collect()
    }

    /// Returns what one method of one connection asks this host to perform, when it asks for
    /// anything.
    fn reverse_operation(
        &self,
        connection: GatewayConnectionId,
        method: &UpstreamMethod,
    ) -> Option<kr_protocol::gateway::ReverseOperation> {
        self.gateway
            .connection(connection)
            .and_then(|held| held.table.reverse_of(method))
    }

    /// Records one native request the core has read, before anything is done with it.
    ///
    /// `private` is whether privacy mode stood when it was read. The record keeps it for good: what
    /// any component is handed of the request later is made in privacy mode, however many times it
    /// is decoded and whatever privacy mode is then.
    fn record_native(
        &mut self,
        connection: GatewayConnectionId,
        forwarded: &Forwarded,
        frame: &[u8],
        now: TimestampMs,
        private: bool,
    ) -> Result<Option<PendingResource>> {
        // Before anything is counted, recorded or suspended. An upstream that mints an identifier
        // in this host's own namespace is an upstream whose next response this host could not tell
        // from an answer to a request of its own, and a refusal that left a resource, a ledger row
        // and a retained source behind it would have made the ambiguity anyway.
        if let Some(request) = forwarded.request.as_ref()
            && crate::broker::duplex::is_host_minted(&request.upstream)
        {
            return Err(BrokerError::invalid(format!(
                "{} begins with {}, which names the requests this host sends, and an upstream \
                 request cannot be one of those",
                request.upstream,
                crate::broker::duplex::HOST_REQUEST_PREFIX
            )));
        }
        let application_instance_id = self
            .gateway
            .instance_of(connection)
            .ok_or_else(|| BrokerError::unknown(format!("no gateway connection {connection}")))?;
        // The native path keeps working while the journal is faulted. What the gap records is
        // that it did.
        self.volatile.note_native_request();

        if forwarded.suspends_rich_mutations
            && let Some(instance) = self.instances.get_mut(&application_instance_id)
        {
            instance.rich_suspension = Some(format!(
                "{} is not classified by this connector's table, so what it changed is unknown",
                forwarded.method
            ));
            instance.stream.note_unlisted();
        }

        let Some(request) = forwarded.request.clone() else {
            return Ok(None);
        };
        if !forwarded.expects_response {
            return Ok(None);
        }
        // The frame *is* the source event, and the broker records it here rather than trusting a
        // caller to record it and then to name the right one. That is what ties an interpretation
        // to the bytes it is an interpretation of. It is built now and retained only once the
        // admission has been written, because retaining evicts, and a refused request must not
        // cost an accepted one its source.
        let instance = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        let source_generation = instance.source_generation;
        let source = SourceEventHandle::new(format!("src-{}", kr_ipc::new_uuid()))
            .map_err(|error| BrokerError::invalid(format!("source handle: {error}")))?;
        // A request that carries a credential is forwarded as it is and kept nowhere: no source
        // event holds its bytes, so no decoder and no view can be given them.
        let keeps_source = !forwarded.classification.carries_credentials();
        let source_frame = keeps_source
            .then(|| SourceFrame::new(source.clone(), source_generation, frame, now))
            .transpose()?;
        if self.arbitration.holds_request(&request) {
            return Err(BrokerError::invalid(format!(
                "{request} already names a pending resource"
            )));
        }
        let mut resource = PendingResource {
            resource_id: PendingResourceId::new(Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes())),
            application_instance_id,
            request,
            kind: PendingKind::ReverseRpc,
            method: forwarded.method.clone(),
            classification: forwarded.classification,
            source_generation,
            state: PendingState::Pending,
            durability: self.volatile.durability(),
            deadline_ms: Nullable::null(),
            recorded_at: now,
            // Opaque. A decoder's verified interpretation is what makes it answerable.
            interpretation_verified: false,
        };
        // What decides whether the row is written is whether the ledger can take a write now,
        // the same predicate every later transition uses. What the record *says* about itself is
        // the mode's own durability, which is the honest label for a resource admitted while a
        // gap was open.
        // The record and the event that announces it, in one transaction: a request this host
        // took is a state change, and section 24 puts the change and its announcement together.
        let mut event = self.next_transition_event(
            &resource,
            now,
            crate::broker::ledger::TransitionCause::Recorded,
            None,
        );
        // The request is the package's whose table read it, and it stays that package's whatever
        // becomes of the connection: the package is kept with the source frame, held for the
        // identifier, and written with the record, so a restart knows it too.
        let recorder = self.connection_package(connection);
        if self.volatile.writes_are_durable() {
            match self
                .ledger
                .record_opaque(&resource, recorder.as_ref(), &event)
            {
                Ok(()) => {}
                // The store failed under a native request. The fence goes up here, in memory, and
                // the request is kept as what it now is: a resource of the gap, announced and not
                // written, which the recovery that commits the gap commits.
                Err(BrokerError::StoreFault { detail }) => {
                    self.fence(&detail, now);
                    resource.durability = kr_protocol::session::Durability::Volatile;
                    event.durability = kr_protocol::session::Durability::Volatile;
                    self.announced_without_record(&event);
                }
                Err(error) => return Err(error),
            }
        } else {
            self.announced_without_record(&event);
        }
        self.remember(&event);
        self.publish(&resource, &event);
        self.arbitration
            .record(resource.clone(), None, keeps_source.then_some(source))?;
        self.arbitration
            .set_made_in_privacy(resource.resource_id, private);
        // A request recorded while a recovery is running belongs to an upstream that has not said
        // what it still holds, so it joins what that recovery owes.
        self.volatile.owe_one(application_instance_id, connection);
        if let Some(recorder) = recorder.as_ref() {
            self.connection_packages
                .entry(connection)
                .or_insert_with(|| recorder.clone());
        }
        if let (Some(instance), Some(source_frame)) = (
            self.instances.get_mut(&application_instance_id),
            source_frame,
        ) {
            instance.retain(source_frame, recorder);
        }
        Ok(Some(resource))
    }

    /// Takes the claim on one pending resource.
    ///
    /// The recheck covers everything that could have changed while the answer was being encoded:
    /// the resource's own state, its deadline, the instance it belongs to, the generation that
    /// produced it, whether the decoder that interpreted it may still encode an answer, and whether
    /// the connection the answer goes out on still reads that decoder's package's table.
    fn claim_in(
        &mut self,
        resource_id: PendingResourceId,
        actor_id: &ActorId,
        now: TimestampMs,
    ) -> Result<Claim> {
        self.volatile.require_rich_work()?;
        self.recheck_answerable(resource_id)?;
        let transition = self.arbitration.plan_claim(resource_id, actor_id, now)?;
        let claim = transition
            .claim()
            .cloned()
            .ok_or_else(|| BrokerError::invalid("a claim transition carries a claim"))?;
        // A claim is new rich work, and new rich work is never taken without its record.
        self.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::RichClaim,
            Some(actor_id.clone()),
            OnStoreFault::Refuse,
        )?;
        Ok(claim)
    }

    /// Gives a claim back. See [`Broker::release_claim`].
    fn release_claim_in(&mut self, claim: &Claim, now: TimestampMs) -> Result<PendingResource> {
        let transition = self.arbitration.plan_release(claim)?;
        let actor_id = Some(claim.actor_id.clone());
        // Giving a claim back undoes rich work rather than starting it, so it happens whether or
        // not the store can record it: a resource left claimed by nobody is answerable by nobody.
        self.commit_transition(
            transition,
            now,
            crate::broker::ledger::TransitionCause::RichClaim,
            actor_id,
            OnStoreFault::CarryOn,
        )
    }

    /// Reserves one claimed resource's single transmission, and prepares the answer that will go.
    ///
    /// This is the last gate before an answer becomes transmissible, and it is one operation
    /// because everything it checks can change between the claim and the dispatch. Under the lock
    /// it rechecks that rich work is admitted at all, that the resource is still answerable by
    /// this claim, that the decision is one the upstream actually offered, and that no answer has
    /// been admitted already. The durable marker is not written here: it goes in immediately
    /// before the bytes, in [`Broker::commit_dispatch`].
    fn admit_dispatch_in(
        &mut self,
        claim: &Claim,
        option_id: &str,
        encoded: Option<&[u8]>,
    ) -> Result<DispatchAdmission> {
        // Fenced rich work is fenced here too. Without this a claim taken before the journal
        // faulted could dispatch inside the gap, with no durable marker to stop a second answer.
        self.volatile.require_rich_work()?;
        self.recheck_answerable(claim.resource_id)?;
        let entry = self.ledger.decoding(claim.resource_id)?.ok_or_else(|| {
            BrokerError::PreconditionFailed {
                detail: format!(
                    "{} has no recorded interpretation, so there is nothing to answer",
                    claim.resource_id
                ),
            }
        })?;
        if !entry.offers(option_id) {
            return Err(BrokerError::PreconditionFailed {
                detail: format!("{option_id} is not one of the decisions this request offered"),
            });
        }
        let transition = self.arbitration.plan_dispatch(claim)?;
        let connection = transition.resource.request.connection;
        // The answer is prepared here, from the connection's own qualified table, so the
        // admission and the bytes it authorises are one object. The marker is not written yet:
        // this reserves the resource's one transmission, and the marker goes in immediately
        // before the bytes, so an admission that is abandoned leaves the resource answerable.
        // The bytes a component encoded are adopted only if they pass the checks any response on
        // the connection passes; without them the answer is the connection's table's.
        let response = match encoded {
            Some(bytes) => self
                .gateway
                .adopt_encoded(
                    connection,
                    &entry.upstream_request_id,
                    &entry.method,
                    option_id,
                    bytes,
                )
                .inspect_err(|_| {
                    // A person is told that the component's bytes were refused, in a fixed word
                    // and never in the component's own.
                    self.note_component_in(
                        entry.binding_id,
                        crate::broker::component::ComponentNote::Encoding(
                            crate::broker::encode::NotEncoded::NotAnAnswer,
                        ),
                    );
                })?,
            None => self.gateway.prepare_response(
                connection,
                &entry.upstream_request_id,
                &entry.method,
                option_id,
            )?,
        };
        let resource = self.arbitration.commit(transition)?;
        let provenance = self
            .gateway
            .provenance(connection)
            .unwrap_or(ActionProvenance::UpstreamTypedRpc);
        Ok(DispatchAdmission {
            resource,
            option_id: option_id.to_owned(),
            method: entry.method,
            upstream_request_id: entry.upstream_request_id,
            connection,
            response,
            provenance,
        })
    }

    /// Issues an action token for one invocation. See [`Broker::issue_token`].
    fn issue_token_in(
        &mut self,
        binding_id: BrokerBindingId,
        invocation: &Invocation,
        now: TimestampMs,
    ) -> Result<ActionToken> {
        self.volatile.require_rich_work()?;
        let grants = self.check_invocation(binding_id, invocation)?;
        self.tokens.issue(binding_id, &grants, invocation, now)
    }

    /// Spends an action token against a returned effect plan. See [`Broker::spend_token`].
    fn spend_token_in(&mut self, claim: &ActionTokenClaim) -> Result<ActionToken> {
        // The record is consumed before anything is checked. A token whose spending is refused —
        // by the fence, by a withdrawn grant, by a revision that moved — is a token nobody will
        // spend, and leaving it in the store would hold a slot against every later invocation.
        let spent = self.tokens.spend_checked(claim);
        self.volatile.require_rich_work()?;
        let (token, binding_id, capability) = spent?;
        // The token has been consumed. Whatever follows, it cannot be spent again, so a failed
        // authority check costs the caller its invocation rather than giving it another attempt.
        let invocation = Invocation {
            actor_id: token.actor_id.clone(),
            grant: token.grant,
            grant_id: token.grant_id.as_ref().copied(),
            application_instance_id: token.application_instance_id,
            binding_revision: token.binding_revision,
            action: token.action.clone(),
            draft_id: token.draft_id.as_ref().copied(),
            capability: capability.clone(),
            parameters: Vec::new(),
        };
        self.check_invocation(binding_id, &invocation)?;
        Ok(token)
    }

    /// Admits one agent mutation, with every check and the transport in one operation.
    ///
    /// Section 11 puts arbitration and authority behind one serial boundary, and this is where a
    /// mutation crosses it. Everything the operation depends on is read and checked against the
    /// state as it stands here: the fence, the instance, its suspension, the binding revision, the
    /// turn, the component answerable for the dispatch and the capability. The transport is taken
    /// too rather than looked up later, so the admission a caller holds is authority over a
    /// specific upstream rather than permission to go and find one.
    #[allow(clippy::too_many_arguments)]
    fn admit_mutation_in(
        &mut self,
        target: &kr_protocol::agent::AgentMutationTarget,
        capability: Option<CapabilityId>,
        operation: kr_protocol::gateway::RichOperation,
        turn_id: Option<AgentTurnId>,
        responsible: crate::broker::methods::Responsible,
        body: crate::broker::methods::UpstreamBody,
        transport: Option<std::sync::Arc<dyn crate::broker::methods::UpstreamDispatch>>,
        now: TimestampMs,
    ) -> Result<crate::broker::methods::MutationAdmission> {
        let application_instance_id = target.subject.application_instance_id;
        if self.session_id != target.subject.session_id {
            return Err(BrokerError::unknown(format!(
                "this worker does not serve session {}",
                target.subject.session_id
            )));
        }
        // Rich work is fenced while the journal is faulted, and a mutation is rich work. The
        // refusal is counted in the gap, because a gap that does not say what it cost is a gap
        // nobody can reconcile.
        if let Err(error) = self.volatile.require_rich_work() {
            self.volatile.note_fenced();
            return Err(error);
        }
        let instance = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| unknown_instance(application_instance_id))?;
        // Nothing carries an operation to an instance with no transport bound. Section 9 makes a
        // refusal this host can decide a rejection rather than an outcome nobody can establish.
        // An answer names the transport of the connection whose resource it resolves; everything
        // else takes the instance's own.
        let dispatch = transport
            .or_else(|| instance.dispatch.clone())
            .ok_or_else(|| BrokerError::UnsupportedCapability {
                detail: format!(
                    "nothing carries a {operation} to {application_instance_id}: this instance \
                     has no upstream transport bound, so the operation is refused rather than \
                     reported as applied"
                ),
            })?;
        let thread_id = instance.thread_id.clone();
        let request = crate::broker::methods::UpstreamRequest {
            admitted: crate::broker::methods::Admitted::new(),
            application_instance_id,
            binding_revision: target.binding_revision,
            operation,
            thread_id,
            turn_id,
            body,
        };
        // The suspension, the binding revision and the turn (read here rather than before the
        // lock: a turn that ended between the two would otherwise be steered) are the checks that
        // every later ask of this admission makes again. The component answerable for the
        // dispatch and the capability are the first admission's alone.
        let against = crate::broker::methods::AdmittedAgainst::new(
            application_instance_id,
            target.binding_revision,
        );
        self.checks(
            &against,
            &request,
            now,
            crate::broker::methods::Ask::First {
                responsible,
                capability: capability.as_ref(),
            },
        )?;
        Ok(crate::broker::methods::MutationAdmission::new(
            request,
            dispatch,
            responsible,
            capability,
            now,
        ))
    }

    /// Reconciles one connection's records with what its upstream still has pending, writing each
    /// transition with its record: none is taken while the fence is up, or when the store refuses
    /// it, and the first refusal stops the pass.
    fn reconcile_in(
        &mut self,
        scope: ReconcileScope,
        still_open: &[DownstreamRequestId],
        now: TimestampMs,
    ) -> Result<()> {
        for transition in self.arbitration.plan_reconcile(scope, still_open) {
            self.commit_transition(
                transition,
                now,
                crate::broker::ledger::TransitionCause::Reconciliation,
                None,
                OnStoreFault::Refuse,
            )?;
        }
        Ok(())
    }

    /// Settles what one connection left unresolved, because its upstream is gone and nothing will
    /// reopen it: an upstream that holds nothing.
    ///
    /// Every unresolved resource is planned once, up front, and committed in turn; a transition
    /// that fails does not stop the ones after it, and the first failure is returned with how many
    /// committed. While the ledger cannot take writes the resource is marked volatile before it
    /// is committed, because a transition planned before the fence rose carries the durability it
    /// was planned with, and a resource that lived through a gap says so for the rest of its
    /// life. A store that fails under a transition keeps it as a transition of the gap
    /// ([`OnStoreFault::CarryOn`]), because what ended has ended whether or not it can be recorded
    /// now.
    fn settle_ended(&mut self, scope: ReconcileScope, now: TimestampMs) -> (usize, Result<()>) {
        let mut committed = 0;
        let mut failed = Ok(());
        for mut transition in self.arbitration.plan_reconcile(scope, &[]) {
            if !self.volatile.writes_are_durable() {
                transition.resource.durability = kr_protocol::session::Durability::Volatile;
            }
            match self.commit_transition(
                transition,
                now,
                crate::broker::ledger::TransitionCause::Reconciliation,
                None,
                OnStoreFault::CarryOn,
            ) {
                Ok(_) => committed += 1,
                Err(error) => {
                    if failed.is_ok() {
                        failed = Err(error);
                    }
                }
            }
        }
        (committed, failed)
    }

    /// Returns one action's current declaration, under the lock this state is read with.
    fn registered_action_in(
        &self,
        binding_id: BrokerBindingId,
        action: &ActionName,
    ) -> Result<Option<crate::broker::methods::RegisteredAction>> {
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        Ok(binding.actions.get(action).cloned())
    }

    /// Rechecks one spent token's own authority, under the lock this state is read with.
    fn check_invocation_for(
        &self,
        binding_id: BrokerBindingId,
        token: &ActionToken,
        capability: Option<CapabilityId>,
    ) -> Result<BrokerGrants> {
        // Rich work is fenced while the journal is faulted, and carrying a component's effect is
        // rich work. A fence that came down while the component was preparing its plan is the
        // same refusal as a grant withdrawn while it was preparing one.
        self.volatile.require_rich_work()?;
        let invocation = Invocation {
            actor_id: token.actor_id.clone(),
            grant: token.grant,
            grant_id: token.grant_id.as_ref().copied(),
            application_instance_id: token.application_instance_id,
            binding_revision: token.binding_revision,
            action: token.action.clone(),
            draft_id: token.draft_id.as_ref().copied(),
            capability: capability.map(|capability| (capability, None)),
            parameters: Vec::new(),
        };
        self.check_invocation(binding_id, &invocation)
    }

    /// Reads one action's current declaration and checks what the call says about it.
    ///
    /// It reads the declaration under the broker's own lock, which is what keeps a replacement
    /// registration from landing between the read and the admission that depends on it.
    fn check_action_in(
        &self,
        binding_id: BrokerBindingId,
        params: &kr_protocol::agent::PluginActionInvokeParams,
    ) -> Result<crate::broker::methods::RegisteredAction> {
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        let registered = binding
            .actions
            .get(&params.action)
            .cloned()
            .ok_or_else(|| {
                BrokerError::unknown(format!(
                    "{} is not an action {} registered",
                    params.action, params.plugin_id
                ))
            })?;
        if registered.effect != kr_protocol::authority::EffectClass::Write {
            return Err(BrokerError::invalid(format!(
                "{} is a read, and this is the write path",
                params.action
            )));
        }
        if !registered.needs_draft && params.draft_id.is_present() {
            return Err(BrokerError::invalid(format!(
                "{} acts on no draft and this call named one",
                params.action
            )));
        }
        Ok(registered)
    }

    /// Returns the tables this host pinned for one installation's package.
    #[cfg(any(unix, test, feature = "testing"))]
    fn pinned_table(
        &self,
        application_instance_id: ApplicationInstanceId,
        plugin_id: &PluginId,
    ) -> Result<PinnedTable> {
        self.pinned_tables
            .get(&(application_instance_id, plugin_id.clone()))
            .cloned()
            .ok_or_else(|| {
                BrokerError::denied(format!(
                    "no declarative table of {plugin_id} is pinned for \
                     {application_instance_id}, and the core interprets frames only with a table \
                     this host installed"
                ))
            })
    }

    /// Mints the next gateway connection identifier, above everything this ledger has seen.
    fn mint_connection(&mut self) -> GatewayConnectionId {
        self.next_connection = self.next_connection.saturating_add(1);
        GatewayConnectionId::new(self.next_connection)
    }

    /// Wakes whoever follows what the session's application is doing.
    fn application_changed(&self) {
        self.application_changes.notify_waiters();
    }

    /// Returns the turn one instance is running, where it is running one.
    fn running_turn(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Result<Option<AgentTurnId>> {
        self.instances
            .get(&application_instance_id)
            .map(|instance| instance.turn_id.clone())
            .ok_or_else(|| unknown_instance(application_instance_id))
    }

    /// Returns what one resource a caller names is: the live record while the live arbitration
    /// holds it, and the ledger's record of how it ended once its settlement is final and it has
    /// been forgotten ([`Arbitration::forget_resolved`]).
    ///
    /// A caller that names a forgotten resource is refused for the reason it was refused while the
    /// live record was held, checked in the same order: the resource's owner, then that it ended.
    /// A resource the ledger does not hold as ended is one this broker does not hold.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a resource this broker does not hold, and what
    /// the ledger's read fails with.
    fn resource(&self, resource_id: PendingResourceId) -> Result<PendingResource> {
        if let Some(pending) = self.arbitration.get(resource_id) {
            return Ok(pending.resource.clone());
        }
        match self.ledger.pending(resource_id)? {
            Some(recorded) if recorded.state.is_terminal() => Ok(recorded),
            _ => Err(BrokerError::unknown(format!(
                "no pending resource {resource_id}"
            ))),
        }
    }

    /// Returns the binding whose decoder interpreted one resource, where one did: the live
    /// record's, or the ledger's record of the interpretation once the resource has been
    /// forgotten.
    ///
    /// # Errors
    ///
    /// Returns what the ledger's read fails with.
    fn decoder_of(&self, resource_id: PendingResourceId) -> Result<Option<BrokerBindingId>> {
        if let Some(pending) = self.arbitration.get(resource_id) {
            return Ok(pending.decoder);
        }
        Ok(self
            .ledger
            .decoding(resource_id)?
            .map(|entry| entry.binding_id))
    }

    /// Checks the component answerable for one dispatch, at admission.
    ///
    /// A fault disables one binding's rich capabilities. Asking only whether *every* binding is
    /// disabled would let an unrelated working component admit a mutation through the one that is
    /// not working, so the binding that actually carries this dispatch is the one checked.
    fn check_responsible(
        &self,
        application_instance_id: ApplicationInstanceId,
        responsible: crate::broker::methods::Responsible,
    ) -> Result<()> {
        match responsible {
            crate::broker::methods::Responsible::Binding(binding_id) => {
                let binding = self
                    .bindings
                    .get(&binding_id)
                    .ok_or_else(|| unknown_binding(binding_id))?;
                if binding.application_instance_id != application_instance_id {
                    return Err(BrokerError::denied(format!(
                        "binding {binding_id} is not bound to {application_instance_id}"
                    )));
                }
                if let Some(reason) = binding.rich_disabled.as_ref() {
                    return Err(BrokerError::component_disabled(reason));
                }
                Ok(())
            }
            // No component gives a prompt, a steer or a cancellation its meaning: the connector
            // that owns the connection encodes it. What would stop one is every component of the
            // instance being disabled, because then nothing is interpreting this upstream at all.
            crate::broker::methods::Responsible::Transport => {
                let mut bound = self
                    .bindings
                    .values()
                    .filter(|binding| binding.application_instance_id == application_instance_id)
                    .peekable();
                if bound.peek().is_some() && bound.all(|binding| binding.rich_disabled.is_some()) {
                    return Err(BrokerError::UnsupportedCapability {
                        detail: format!(
                            "every component bound to {application_instance_id} has had its rich \
                             capabilities disabled"
                        ),
                    });
                }
                Ok(())
            }
        }
    }

    /// Commits one planned transition and tells every authorised observer about it.
    ///
    /// Three things happen in one place because they are one fact. The transition and the event
    /// that announces it are written in one ledger transaction, so a crash cannot leave a change
    /// nobody was told about. The arbitration is then committed. And the observers are told while
    /// this lock is still held.
    ///
    /// That last part is the ordering guarantee. Two tasks settling two resources of one instance
    /// are serialised by this lock, so the order the observers are told in is the order the
    /// transitions committed in. Publishing after the lock was given back can be overtaken, and an
    /// observer would then read a `Pending` after the `Resolved` that replaced it. Publication
    /// itself never blocks: each observer's queue is bounded and a subscriber that has stopped
    /// reading is withdrawn rather than waited for.
    fn commit_transition(
        &mut self,
        mut transition: Transition,
        now: TimestampMs,
        cause: crate::broker::ledger::TransitionCause,
        actor_id: Option<ActorId>,
        on_fault: OnStoreFault,
    ) -> Result<PendingResource> {
        if on_fault == OnStoreFault::Refuse && !self.volatile.writes_are_durable() {
            return Err(BrokerError::LedgerUnavailable {
                detail: format!(
                    "the journal is faulted{}, and a {} is never taken without its record",
                    self.fault_said(),
                    cause.as_str().replace('_', " ")
                ),
            });
        }
        let mut event = self.next_transition_event(&transition.resource, now, cause, actor_id);
        match self.write_transition(&transition, now, &event) {
            Ok(()) => {}
            // The store failed under this transition. The fence goes up here, under this lock,
            // before anything else is decided. What happens next is the transition's own: a native
            // one, or the record of something that has already happened, is kept in memory as a
            // transition of the gap, announced and not written, and the recovery that commits the
            // gap commits it; new rich work and a reconciliation are refused instead, because
            // neither may proceed without its record.
            Err(BrokerError::StoreFault { detail }) => {
                self.fence(&detail, now);
                if on_fault == OnStoreFault::Refuse {
                    return Err(BrokerError::StoreFault { detail });
                }
                transition.resource.durability = kr_protocol::session::Durability::Volatile;
                event.durability = kr_protocol::session::Durability::Volatile;
                self.announced_without_record(&event);
            }
            Err(error) => return Err(error),
        }
        // Recorded as this resource's latest only once the write has succeeded, so a transition
        // that failed does not become the parent of one that did.
        self.remember(&event);
        let settled = self.arbitration.commit(transition)?;
        self.publish(&settled, &event);
        // A resource whose connection has already gone, restored after a restart or settled by a
        // recovery's pass, is final as soon as its settlement is written.
        if settled.state.is_terminal() && !self.gateway.contains(settled.request.connection) {
            self.forget_resolved();
        }
        Ok(settled)
    }

    /// Forgets every settled resource whose settlement is final (see
    /// [`Arbitration::forget_resolved`]).
    ///
    /// It runs where a settlement can become final: a settlement written after its connection
    /// has gone, a connection or channel closing, and a recovery writing the gap. What a settled
    /// resource of a connection that is still open is asked is answered from the live record,
    /// and what one that has been forgotten is asked is answered from the ledger's
    /// ([`BrokerState::resource`]).
    fn forget_resolved(&mut self) {
        let gap_open = !self.volatile.writes_are_durable();
        let gateway = &self.gateway;
        self.arbitration
            .forget_resolved(|connection| gateway.contains(connection), gap_open);
    }

    /// Takes the next position in this broker's stream of transitions.
    ///
    /// A transition whose durable write then fails leaves its number unused. The cursor says what
    /// order things happened in; it does not promise that every number was spent. A consumer
    /// deduplicates on the event's own identifier, which is what section 24 makes immutable.
    ///
    /// A transition made while the journal is faulted is published and not recorded, exactly as
    /// the resource itself is: the event says `volatile`, and the gap is what records that the
    /// stretch happened at all. Across a restart the numbering resumes above the recorded events.
    /// Under the cursor-reset contract in [`Broker::transitions_after`], if an observer reconnects
    /// with a volatile cursor beyond the durable boundary, the cursor is reset to the start of the
    /// stream so that subsequent durable events are never hidden.
    fn next_transition_event(
        &mut self,
        resource: &PendingResource,
        now: TimestampMs,
        cause: crate::broker::ledger::TransitionCause,
        actor_id: Option<ActorId>,
    ) -> crate::broker::ledger::TransitionEvent {
        let sequence = self.next_event;
        self.next_event = self.next_event.saturating_add(1);
        let binding_revision = self
            .instances
            .get(&resource.application_instance_id)
            .map_or_else(
                || AgentBindingRevision::new(0),
                |instance| instance.binding_revision,
            );
        let parent_sequence = self.announced.get(&resource.resource_id).copied();
        crate::broker::ledger::TransitionEvent {
            sequence,
            event_id: Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes()),
            application_instance_id: resource.application_instance_id,
            resource_id: resource.resource_id,
            binding_revision,
            state: resource.state,
            classification: resource.classification,
            content: crate::broker::ledger::content_class(resource),
            durability: resource.durability,
            cause,
            actor_id,
            causal_root: resource.request.to_string(),
            parent_sequence,
            recorded_at: now,
        }
    }

    /// Notes one position that was announced and could not be written.
    ///
    /// No read returns it, so a consumer reading from below it is told that something after its
    /// cursor is lost rather than handed a shorter history it would take for a complete one.
    fn announced_without_record(&mut self, event: &crate::broker::ledger::TransitionEvent) {
        self.unrecorded_after = self.unrecorded_after.max(event.sequence);
    }

    /// Records one written event as the latest about its resource, so the next names it.
    ///
    /// A resource that has reached a state nothing follows has no next event, so it stops being
    /// remembered rather than staying for the life of the process.
    fn remember(&mut self, event: &crate::broker::ledger::TransitionEvent) {
        if event.state.is_terminal() {
            self.announced.remove(&event.resource_id);
        } else {
            self.announced.insert(event.resource_id, event.sequence);
        }
    }

    /// Tells every authorised observer of one instance what its resource became.
    ///
    /// Who is authorised is this state's own answer: a connection observes the instance it was
    /// opened against, and nothing else is told.
    fn publish(&self, resource: &PendingResource, event: &crate::broker::ledger::TransitionEvent) {
        self.application_changed();
        let authorised: Vec<GatewayConnectionId> = self
            .gateway
            .observers(resource.application_instance_id)
            .collect();
        self.watchers.publish(
            &authorised,
            &crate::broker::duplex::ResourceTransition {
                sequence: event.sequence,
                event_id: event.event_id,
                application_instance_id: resource.application_instance_id,
                resource_id: resource.resource_id,
                binding_revision: event.binding_revision,
                state: resource.state,
                content: event.content,
                durability: event.durability,
                cause: event.cause,
                actor_id: event.actor_id.clone(),
                causal_root: event.causal_root.clone(),
                parent_sequence: event.parent_sequence,
            },
        );
    }

    /// Writes one planned transition durably, conditional on the state it expects to find.
    ///
    /// A volatile record is not written: that is what volatile means, and writing it would be the
    /// manufactured durable history section 11 forbids. The event goes with it or not at all, so
    /// the outbox never records a transition the ledger does not hold.
    fn write_transition(
        &mut self,
        transition: &Transition,
        now: TimestampMs,
        event: &crate::broker::ledger::TransitionEvent,
    ) -> Result<()> {
        // What decides whether a write happens is whether the ledger can take one now, not the
        // evidence quality of the resource's own history. A resource that lived through a gap
        // keeps `durability = volatile` for ever, because that is what its history was; its later
        // transitions are still written down.
        if !self.volatile.writes_are_durable() {
            self.announced_without_record(event);
            return Ok(());
        }
        self.ledger.settle_pending(
            &transition.resource,
            transition.from,
            transition.marker(),
            now,
            event,
        )
    }

    /// Checks that a binding holds every grant a plugin action's admission required of it, from
    /// the binding's grants alone.
    ///
    /// The first admission asks it at the token's spend and in the effect's validation, and every
    /// later ask of the same admission asks it again, because a narrower installation removes a
    /// grant at once and moves no revision. It reads no component state and no capability, so it
    /// is the same question each time. A binding that is gone holds no grant: it is refused, never
    /// passed.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a binding this broker does not hold, and
    /// [`BrokerError::Grant`] for the first required grant it does not hold.
    pub(crate) fn check_package_grants(
        &self,
        package: &crate::broker::methods::PackageGrants,
    ) -> Result<()> {
        let binding = self
            .bindings
            .get(&package.binding_id())
            .ok_or_else(|| unknown_binding(package.binding_id()))?;
        for grant in package.required().iter() {
            binding.grants.require(grant)?;
        }
        Ok(())
    }

    /// Checks everything an invocation depends on against what this broker holds now.
    fn check_invocation(
        &self,
        binding_id: BrokerBindingId,
        invocation: &Invocation,
    ) -> Result<BrokerGrants> {
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        if binding.application_instance_id != invocation.application_instance_id {
            return Err(BrokerError::denied(format!(
                "binding {binding_id} is not bound to {}",
                invocation.application_instance_id
            )));
        }
        if let Some(reason) = binding.rich_disabled.as_ref() {
            return Err(BrokerError::binding_disabled(reason));
        }
        self.check_package_grants(&crate::broker::methods::PackageGrants::requiring(
            binding_id,
            invocation.grant,
        ))?;
        let instance = self
            .instances
            .get(&invocation.application_instance_id)
            .ok_or_else(|| unknown_instance(invocation.application_instance_id))?;
        if let Some(reason) = instance.suspension_reason() {
            return Err(BrokerError::mutations_suspended(reason));
        }
        if instance.binding_revision != invocation.binding_revision {
            return Err(BrokerError::StaleBinding {
                detail: format!(
                    "this action was prepared at binding revision {} and the binding is at {}",
                    invocation.binding_revision, instance.binding_revision
                ),
            });
        }
        // The capability is rechecked independently of the grant, because the two answer separate
        // questions and either can have changed since the caller read it.
        if let Some((capability_id, read_at)) = invocation.capability.as_ref() {
            self.capabilities.recheck(
                invocation.application_instance_id,
                capability_id,
                *read_at,
            )?;
        }
        Ok(binding.grants.clone())
    }

    /// Checks that a capability record is about the installation it names.
    ///
    /// Evidence that names a binary, a package, a publisher, a schema, a launch profile or a
    /// binding has to name *this* one. Without the check a record gathered against another binary
    /// or another package would be accepted for this instance and would then pass every later
    /// recheck, because those compare the revision and the state and not what the evidence was
    /// about.
    ///
    /// Every field is compared against something this host established itself, and a field it
    /// cannot check is a field it refuses. Evidence about a binary this host has no recorded
    /// launch for says nothing verifiable about the process that is running.
    fn check_evidence_identity(&self, record: &InstanceCapabilityRecord) -> Result<()> {
        let instance = self
            .instances
            .get(&record.application_instance_id)
            .ok_or_else(|| unknown_instance(record.application_instance_id))?;
        if let Some(profile_id) = record.identity.profile_id.as_ref()
            && instance.profile_id.as_ref() != Some(profile_id)
        {
            return Err(BrokerError::invalid(format!(
                "this evidence was gathered under launch profile {profile_id}, and the instance \
                 was launched under another"
            )));
        }
        if let Some(digest) = record.identity.binary_digest.as_ref() {
            // The launch profile is where this host recorded what it resolved and started. An
            // instance it adopted rather than launched has no profile and still has a managed
            // process, whose handle names the executable this host is talking to. Either is an
            // identity this host established; with neither there is nothing to check against, and
            // an unverifiable claim about the running binary is the one worth making falsely.
            let known = self
                .profiles
                .profile_of(record.application_instance_id)
                .map(|profile| profile.binary.digest)
                .or_else(|| {
                    instance
                        .process
                        .as_ref()
                        .map(|process| process.handle.executable_digest)
                })
                .ok_or_else(|| {
                    BrokerError::invalid(
                        "this evidence names a binary and this host has neither a launch profile \
                         nor a managed process for this instance, so there is nothing to check it \
                         against",
                    )
                })?;
            if &known != digest {
                return Err(BrokerError::invalid(
                    "this evidence was gathered against another binary than the one running",
                ));
            }
        }
        let binding = match record.identity.binding_id.as_ref() {
            Some(binding_id) => {
                let binding = self
                    .bindings
                    .get(binding_id)
                    .ok_or_else(|| unknown_binding(*binding_id))?;
                if binding.application_instance_id != record.application_instance_id {
                    return Err(BrokerError::invalid(format!(
                        "binding {binding_id} is not bound to {}",
                        record.application_instance_id
                    )));
                }
                Some(binding)
            }
            None => None,
        };
        // The package, its bytes and its publisher, against the binding the evidence came through
        // or the table this host pinned for that package. A record naming a package this
        // installation does not run is evidence about something else.
        if let Some(plugin_id) = record.identity.plugin_id.as_ref() {
            let installed = binding.map_or_else(
                || {
                    self.pinned_tables
                        .contains_key(&(record.application_instance_id, plugin_id.clone()))
                },
                |binding| &binding.plugin_id == plugin_id,
            );
            if !installed {
                return Err(BrokerError::invalid(format!(
                    "this evidence is about {plugin_id}, which is not installed for {}",
                    record.application_instance_id
                )));
            }
        } else if record.identity.package_digest.is_present()
            || record.identity.publisher_id.is_present()
            || record.identity.schema_version.is_present()
        {
            return Err(BrokerError::invalid(
                "this evidence names a package's bytes, publisher or schema without naming the \
                 package, so there is nothing to check them against",
            ));
        }
        if let Some(package_digest) = record.identity.package_digest.as_ref() {
            let binding = binding.ok_or_else(|| {
                BrokerError::invalid(
                    "this evidence names package bytes and no binding, and a binding is where \
                     this host knows what bytes it loaded",
                )
            })?;
            if &binding.package_digest != package_digest {
                return Err(BrokerError::invalid(
                    "this evidence was gathered against other package bytes than the ones bound",
                ));
            }
        }
        if let Some(publisher_id) = record.identity.publisher_id.as_ref() {
            let installed = binding.map_or_else(
                || {
                    record
                        .identity
                        .plugin_id
                        .as_ref()
                        .and_then(|plugin_id| {
                            self.pinned_tables
                                .get(&(record.application_instance_id, plugin_id.clone()))
                        })
                        .is_some_and(|pinned| &pinned.table.publisher_id == publisher_id)
                },
                |binding| &binding.publisher_id == publisher_id,
            );
            if !installed {
                return Err(BrokerError::invalid(format!(
                    "this evidence names publisher {publisher_id} and another publishes what is \
                     installed here"
                )));
            }
        }
        // The schema the evidence is about is the upstream version the pinned table qualified
        // against. Evidence gathered against another version describes another protocol.
        if let Some(schema_version) = record.identity.schema_version.as_ref() {
            let pinned = record
                .identity
                .plugin_id
                .as_ref()
                .and_then(|plugin_id| {
                    self.pinned_tables
                        .get(&(record.application_instance_id, plugin_id.clone()))
                })
                .ok_or_else(|| {
                    BrokerError::invalid(
                        "this evidence names a schema version and no table is pinned for its \
                         package, so there is nothing to check it against",
                    )
                })?;
            if pinned.table.upstream_protocol_version != schema_version.0 {
                return Err(BrokerError::invalid(format!(
                    "this evidence was gathered against upstream schema {} and {} is pinned here",
                    schema_version.0, pinned.table.upstream_protocol_version
                )));
            }
        }
        if let Some(revision) = record.identity.binding_revision.as_ref()
            && *revision != instance.binding_revision
        {
            return Err(BrokerError::StaleBinding {
                detail: format!(
                    "this evidence was gathered at binding revision {revision} and the binding \
                     is at {}",
                    instance.binding_revision
                ),
            });
        }
        Ok(())
    }

    /// Checks, as an answer's permit is taken, that the decoder that interpreted the resource is
    /// still trusted to answer it.
    ///
    /// The admission checked the whole of [`Self::recheck_answerable`], and a revocation or a fault
    /// that came after it lets what was admitted finish. What an owner withdraws, or a narrower
    /// installation takes away, is the trust itself: no answer is written on the strength of an
    /// authority that is gone.
    pub(crate) fn recheck_answer_trust(&self, resource_id: PendingResourceId) -> Result<()> {
        let pending = self
            .arbitration
            .get(resource_id)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))?;
        let Some(binding_id) = pending.decoder else {
            return Ok(());
        };
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| unknown_binding(binding_id))?;
        if binding.trusted_to_encode(&pending.resource.method) {
            Ok(())
        } else {
            Err(BrokerError::denied(format!(
                "the decoder that interpreted {resource_id} may no longer answer {}",
                pending.resource.method
            )))
        }
    }

    /// Checks that one pending resource is still one an answer may be dispatched for.
    fn recheck_answerable(&self, resource_id: PendingResourceId) -> Result<()> {
        let pending = self
            .arbitration
            .get(resource_id)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))?;
        let instance = self
            .instances
            .get(&pending.resource.application_instance_id)
            .ok_or_else(|| unknown_instance(pending.resource.application_instance_id))?;
        if let Some(reason) = instance.suspension_reason() {
            return Err(BrokerError::mutations_suspended(reason));
        }
        if pending.resource.source_generation != instance.source_generation {
            return Err(BrokerError::StaleBinding {
                detail: format!(
                    "{resource_id} came from generation {} and the binding is at {}",
                    pending.resource.source_generation, instance.source_generation
                ),
            });
        }
        // The decoder that interpreted this request is the one that would encode the answer. If
        // its trust has been withdrawn, its package disabled, or it was never permitted to answer,
        // there is nobody to encode with, and a claim would be a promise this host cannot keep.
        if let Some(binding_id) = pending.decoder {
            let binding = self
                .bindings
                .get(&binding_id)
                .ok_or_else(|| unknown_binding(binding_id))?;
            if !binding.may_encode(&pending.resource.method) {
                return Err(BrokerError::denied(format!(
                    "the decoder that interpreted {resource_id} may no longer answer {}",
                    pending.resource.method
                )));
            }
            // The answer carries the meaning the interpreting package gave the request: the
            // binding that answers is its decoder running that package, and the connection the
            // answer goes out on reads that package's table. An identifier bound to another package
            // after a restart would answer with another meaning, and a connection reading another
            // package's table would write it in another's terms. A connection that is not open
            // carries no answer at all, and is refused where its transport is looked up.
            let entry = self.ledger.decoding(resource_id)?.ok_or_else(|| {
                BrokerError::PreconditionFailed {
                    detail: format!(
                        "{resource_id} has no recorded interpretation, so there is nothing to \
                         answer"
                    ),
                }
            })?;
            let interpreted_by = PackageIdentity::of_entry(&entry);
            if binding.package() != interpreted_by {
                return Err(BrokerError::denied(format!(
                    "{resource_id} was interpreted by {}, and binding {binding_id} now runs {}",
                    interpreted_by.name(),
                    binding.package().beside(&interpreted_by)
                )));
            }
            let connection = pending.resource.request.connection;
            if let Some(present) = self.connection_package(connection)
                && present != interpreted_by
            {
                return Err(BrokerError::denied(format!(
                    "{resource_id} was interpreted by {}, and {connection} now reads the table of \
                     {}",
                    interpreted_by.name(),
                    present.beside(&interpreted_by)
                )));
            }
        }
        Ok(())
    }
}

/// A declared action name, or an argument failure that says why it is not one.
///
/// # Errors
///
/// Returns [`BrokerError::InvalidArgument`] when the text is not a valid action name.
pub fn action_name(text: &str) -> Result<ActionName> {
    ActionName::new(text).map_err(|error| BrokerError::invalid(format!("{text}: {error}")))
}

/// Checks what an operation needs of the turn the instance is running: a turn it names is the
/// one running, and a prompt is not submitted over a running one.
///
/// A prompt submitted over a running turn is not a queue: whether the application takes it as one
/// is not something this host has qualified, so it is refused while a turn is known to run, and
/// the caller queues it or steers the turn. The admission asks this, and so does the take, since a
/// turn starts and ends without moving the binding's revision.
///
/// # Errors
///
/// Returns [`BrokerError::PreconditionFailed`] when either does not hold.
pub(crate) fn check_turn(
    operation: kr_protocol::gateway::RichOperation,
    named: Option<&AgentTurnId>,
    running: Option<&AgentTurnId>,
) -> Result<()> {
    if let Some(turn_id) = named
        && running != Some(turn_id)
    {
        return Err(BrokerError::PreconditionFailed {
            detail: format!("{turn_id} is not the turn this instance is running"),
        });
    }
    if operation == kr_protocol::gateway::RichOperation::PromptSubmit
        && let Some(running) = running
    {
        return Err(BrokerError::PreconditionFailed {
            detail: format!(
                "{running} is running, and a prompt submitted now would not be a queued one: \
                 queue it or steer the turn"
            ),
        });
    }
    Ok(())
}

fn unknown_instance(application_instance_id: ApplicationInstanceId) -> BrokerError {
    BrokerError::unknown(format!("no application instance {application_instance_id}"))
}

/// Lets go of the job `agent` was started in once no instance left in `instances` names it.
///
/// A caller is placed under an agent by that agent's job, and only the instances this broker holds
/// are asked about, so a job whose agent no instance names is one nothing will ask about again.
/// Another instance that names the same agent keeps it.
#[cfg(windows)]
fn release_agent_job(
    instances: &BTreeMap<ApplicationInstanceId, Instance>,
    agent: &ProcessStartIdentity,
) {
    let named = instances.values().any(|instance| {
        instance
            .process
            .as_ref()
            .is_some_and(|launched| launched.process == *agent)
    });
    if !named {
        crate::windows::job::release_agent(agent);
    }
}

/// An agent is started in no job on this platform, so there is nothing to let go of.
#[cfg(not(windows))]
const fn release_agent_job(
    _instances: &BTreeMap<ApplicationInstanceId, Instance>,
    _agent: &ProcessStartIdentity,
) {
}

fn unknown_binding(binding_id: BrokerBindingId) -> BrokerError {
    BrokerError::unknown(format!("no binding {binding_id}"))
}
