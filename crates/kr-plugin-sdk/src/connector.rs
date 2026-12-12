//! The declarative native-proxy table.
//!
//! A native terminal application uses the KalaReach gateway only when its connector supplies a
//! qualified declarative table for framing, request identifiers, response correlation, routing
//! and method classification. Core code interprets that table directly. No Wasm runs on the
//! forwarding path, so a component fault disables rich meaning without stalling or discarding
//! otherwise valid native traffic.
//!
//! Two rules in this module are not configurable, because making them configurable would make
//! them defeatable.
//!
//! * An unclassified method is a mutation. [`ConnectorManifest::classify`] returns
//!   [`MethodClass::Mutation`] for anything the table does not list, so a method a publisher
//!   forgot is treated as capable of changing something.
//! * A transport handle binds the selected executable, launch, upstream identity and environment.
//!   The manifest names a transport kind and its bounded parameters; it never names a URL, a
//!   process or a filesystem path the broker would then open.
//!
//! A table that answers approvals also says where an answer goes: a [`DecisionDestination`] names
//! the routed method that carries it, where the answer repeats the pending request's identifier,
//! where the decision goes and the upstream's own value for each decision. An answer is then
//! written from the table alone, by [`ConnectorManifest::answer`], and carries nothing a caller
//! typed.
//!
//! An event the host sends to the application, a message with no identifier, is written by
//! [`ConnectorManifest::event`] with the same writer: the table places the routed method, and the
//! caller supplies only the places and values of its own members.

use kr_protocol::scalars::Nullable;

use crate::scalars::{SafeInt, U64};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{MethodName, ParameterName, PluginId};
use crate::text::Summary;
use crate::version::{PackageVersion, VersionRange};

/// Maximum number of methods one classification table may list.
pub const MAX_CLASSIFIED_METHODS: usize = 512;

/// Maximum number of segments in a field path.
pub const MAX_FIELD_PATH_DEPTH: usize = 8;

/// Maximum length in bytes of the value an upstream reads for one decision.
pub const MAX_DECISION_VALUE_BYTES: usize = 256;

/// What a native method does to the upstream.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MethodClass {
    /// Reports state without changing it.
    Observation,
    /// Changes something.
    Mutation,
    /// Carries a credential. The broker keeps it and never passes it to a component.
    Credential,
    /// The connector states that this method is outside what it can proxy safely.
    Unsupported,
}

impl MethodClass {
    /// The class the broker assumes for a method the table does not list.
    ///
    /// Section 11 makes any unclassified native request presumed mutation-capable for
    /// rich-state safety, so the default is the conservative one and nothing can change it.
    pub const UNCLASSIFIED: Self = Self::Mutation;
}

/// A bounded path into a decoded native message.
///
/// The grammar is member names and array indices only, with no wildcard, no filter and no
/// recursive descent. The broker evaluates it against every framed message on the forwarding
/// path, so it must cost a fixed number of lookups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct FieldPath {
    /// The path segments, from the root of the message.
    pub segments: Vec<FieldSegment>,
}

/// One segment of a [`FieldPath`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldSegment {
    /// A member of an object.
    Member {
        /// The member name.
        name: String,
    },
    /// An element of an array.
    Index {
        /// The zero-based index.
        index: u32,
    },
}

/// How messages are separated on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Framing {
    /// One JSON document per line.
    LineDelimitedJson {
        /// Maximum bytes in one line.
        max_message_bytes: U64,
    },
    /// A header block with a content length, then the body.
    ContentLength {
        /// The header that carries the length.
        length_header: String,
        /// Maximum bytes in one body.
        max_message_bytes: U64,
    },
    /// A big-endian length prefix, then the body.
    LengthPrefixed {
        /// Width of the length prefix in bytes.
        prefix_bytes: u8,
        /// Maximum bytes in one body.
        max_message_bytes: U64,
    },
    /// Server-sent events.
    ServerSentEvents {
        /// Maximum bytes in one event.
        max_message_bytes: U64,
    },
}

impl Framing {
    /// The smallest and largest message size a framing may declare.
    ///
    /// A framing that accepts nothing cannot carry a message, and one that accepts more than the
    /// control frame limit describes a stream the broker would not read anyway.
    pub const MESSAGE_BYTES_RANGE: std::ops::RangeInclusive<u64> = 1..=(16 * 1024 * 1024);

    /// The prefix widths a length-prefixed framing may declare.
    pub const PREFIX_WIDTHS: &'static [u8] = &[1, 2, 4, 8];

    /// Returns the maximum bytes one framed message may carry.
    #[must_use]
    pub const fn max_message_bytes(&self) -> u64 {
        match self {
            Self::LineDelimitedJson { max_message_bytes }
            | Self::ContentLength {
                max_message_bytes, ..
            }
            | Self::LengthPrefixed {
                max_message_bytes, ..
            }
            | Self::ServerSentEvents { max_message_bytes } => max_message_bytes.get(),
        }
    }
}

/// How the broker reaches the upstream.
///
/// The broker owns the handle. A connector names the kind and its bounded parameters; the
/// executable, launch, upstream identity and environment come from the binding the host made, so
/// a package cannot substitute an arbitrary URL, process or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrokerTransport {
    /// JSON-RPC or JSON lines over the bound process's standard streams.
    Stdio,
    /// A private Unix socket or named pipe the broker created.
    PrivateSocket,
    /// Loopback HTTP to the bound process's advertised port.
    LoopbackHttp,
    /// A WebSocket to the bound process.
    WebSocket,
    /// Server-sent events from the bound process.
    ServerSentEvents,
    /// A bounded byte stream with the connector's own framing.
    ByteStream,
}

/// The top-level members a message is read by, beyond its identifier and its method.
///
/// A table for the application server a native terminal speaks to names them here: the member a
/// request carries its parameters in, the member a successful response carries its result in, and
/// the member a failed response carries its error in. A host that runs such a server treats a
/// frame that names the method member as a request, a frame that names exactly one of the result
/// and error members as a response, and anything else as neither, so the three names and the
/// identifier and method members all differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct MessageMembers {
    /// The member a request carries its parameters in.
    pub params: String,
    /// The member a successful response carries its result in.
    pub result: String,
    /// The member a failed response carries its error in.
    pub error: String,
}

/// How a response is matched to its request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResponseCorrelation {
    /// The response repeats the request identifier at a known path.
    MatchingId {
        /// Where the identifier is in a response.
        id_path: FieldPath,
    },
    /// Responses arrive in request order on a single ordered channel.
    ///
    /// The broker still records each opaque request before forwarding it, so ordering is how a
    /// reply is matched, not a reason to skip the ledger.
    Ordered {},
}

/// One route from a native method to the stream that carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Route {
    /// The method as the table names it.
    pub method: MethodName,
    /// The method name exactly as it appears on the wire.
    pub wire_name: String,
    /// The direction the method travels.
    pub direction: RouteDirection,
}

/// Which way a native method travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RouteDirection {
    /// The application asks KalaReach.
    UpstreamToHost,
    /// KalaReach asks the application.
    HostToUpstream,
    /// Either side may send it.
    Bidirectional,
}

/// One entry in the method classification table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct MethodClassification {
    /// The method.
    pub method: MethodName,
    /// What it does.
    pub class: MethodClass,
    /// What the publisher qualified this classification against.
    pub evidence: Summary,
}

/// The upstream protocol a table is pinned to.
///
/// A table is qualified against one installed protocol version. It is not carried forward to a
/// version nobody tested, because the classification of a method is exactly the kind of thing a
/// protocol revision changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ProtocolPin {
    /// The protocol name as the vendor publishes it.
    pub name: String,
    /// The versions this table was qualified against.
    pub qualified_range: VersionRange,
    /// The exact version the publisher tested.
    pub tested_version: PackageVersion,
}

/// Where an answer to a pending approval goes, and what the upstream reads for each decision.
///
/// The broker answers a pending request by sending one routed method. This says which method,
/// which requests it answers, where the answer repeats the identifier of the request it answers,
/// where the decision goes, and the exact value the upstream reads for each decision a person can
/// make. The identifier comes from the pending request and the value from this mapping, so an
/// answer carries nothing a caller typed: a decision the mapping does not list is refused rather
/// than sent, and an answer cannot name a request other than the one it resolves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct DecisionDestination {
    /// The routed method whose requests this destination answers.
    ///
    /// The upstream sends it; a message of this method is a pending approval. The table
    /// otherwise could not say which of the messages it routes asks for a decision.
    pub answers: MethodName,
    /// The routed method that carries the answer.
    pub method: MethodName,
    /// Where the answer carries the identifier of the request it answers.
    ///
    /// An answer is a response to that request, so this is where the table matches a response to
    /// its request: the path of its [`ResponseCorrelation::MatchingId`].
    pub request_id_path: FieldPath,
    /// Where the answer carries the decision.
    pub decision_path: FieldPath,
    /// Every decision a person can make, and the value the upstream reads for it.
    pub decisions: Vec<DecisionValue>,
}

impl DecisionDestination {
    /// Returns the value the upstream reads for one decision, when the mapping lists it.
    #[must_use]
    pub fn value_for(&self, decision: &ParameterName) -> Option<&str> {
        self.decisions
            .iter()
            .find(|entry| &entry.decision == decision)
            .map(|entry| entry.value.as_str())
    }
}

/// One decision and the upstream's own value for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct DecisionValue {
    /// The decision, as a validated answer names it.
    pub decision: ParameterName,
    /// The value written at the decision path, exactly as the upstream reads it.
    pub value: String,
}

/// How many requests one decision response may answer.
pub const MAX_RESPONSE_METHODS: usize = 8;

/// How many routes of each kind one observation may name.
pub const MAX_OBSERVED_ROUTES: usize = 8;

/// How many conditions one selection route may state, and how many values one condition may list.
///
/// The host tests a request against them as it forwards it, so the cost of the test is fixed.
pub const MAX_REQUEST_CONDITIONS: usize = 8;

/// Where an answer goes when the application reads it as the response to the request it asked.
///
/// An application server that asks its client for a decision reads the answer as the response to
/// that very request: the response repeats the request's identifier, and one member of its result
/// carries the decision. This says which requests are decisions, which member of the result
/// carries the answer, and the value the application reads for each decision a person can make.
/// The identifier comes from the pending request and the value from this mapping, so an answer
/// carries nothing a caller typed. A table answers one way: through a [`DecisionDestination`] or
/// through this, never both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct DecisionResponse {
    /// The routed methods whose requests ask for a decision.
    ///
    /// The application sends them; a message of one of these methods is a pending approval.
    pub answers: Vec<MethodName>,
    /// The member of the response's result that carries the decision.
    pub result_member: String,
    /// Every decision a person can make, and the value the application reads for it.
    pub decisions: Vec<DecisionValue>,
}

impl DecisionResponse {
    /// Returns the value the application reads for one decision, when the mapping lists it.
    #[must_use]
    pub fn value_for(&self, decision: &ParameterName) -> Option<&str> {
        self.decisions
            .iter()
            .find(|entry| &entry.decision == decision)
            .map(|entry| entry.value.as_str())
    }
}

/// The deepest an operation's template may nest.
pub const MAX_TEMPLATE_DEPTH: usize = 8;
/// How many values one operation's template may hold.
pub const MAX_TEMPLATE_NODES: usize = 64;
/// The longest text a literal in a template may be, in bytes.
pub const MAX_TEMPLATE_LITERAL_BYTES: usize = 256;

/// What a hole in an operation's template is filled with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TemplateHole {
    /// The conversation the operation acts in.
    ThreadId,
    /// The turn the operation acts on.
    TurnId,
    /// The text the operation carries.
    Text,
    /// The path of one attachment the operation carries, inside an attachment route's item.
    AttachmentPath,
}

impl TemplateHole {
    /// The member of a hole's object, which holds its name.
    pub const MEMBER: &'static str = "$";

    /// Returns the name a hole is written with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ThreadId => "thread_id",
            Self::TurnId => "turn_id",
            Self::Text => "text",
            Self::AttachmentPath => "attachment_path",
        }
    }

    /// Reads a hole's name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::ThreadId,
            Self::TurnId,
            Self::Text,
            Self::AttachmentPath,
        ]
        .into_iter()
        .find(|hole| hole.as_str() == name)
    }

    /// Returns the hole a value is, where it is one: an object whose one member is
    /// [`Self::MEMBER`], holding a hole's name.
    #[must_use]
    pub fn of(value: &serde_json::Value) -> Option<Self> {
        let members = value.as_object()?;
        if members.len() != 1 {
            return None;
        }
        members
            .get(Self::MEMBER)?
            .as_str()
            .and_then(Self::from_name)
    }
}

/// One of the core's operations as an application server writes it.
///
/// The core writes a prompt, a steer and a cancellation itself, and this says how the application's
/// protocol spells each: the routed method, the request's parameters with a hole where the thread,
/// the turn or the text goes, and where the reply names the turn it started. Nothing else of what
/// the application reads can be said here, so a package cannot make the core send something it did
/// not qualify.
///
/// A hole is a whole value, `{"$": "thread_id"}`, `{"$": "turn_id"}` or `{"$": "text"}`, and the
/// core fills it with a JSON string. Everything else in the template is written as it is. A hole
/// that names `attachment_path` is the one exception: it belongs to the item of an attachment route
/// and nowhere else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct OperationRoute {
    /// The routed method that carries the operation, which travels from the host to the
    /// application.
    pub method: MethodName,
    /// The request's parameters, with a hole where each value the core supplies goes.
    pub params: serde_json::Value,
    /// Where the reply names the turn the operation started, from the root of the reply, where it
    /// names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_turn: Option<FieldPath>,
    /// Where the files a prompt carries go in the request, where the application takes them in
    /// its prompt. Only a prompt submission can state it. An operation that states none is
    /// written as before, and a prompt that carries files is refused by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<AttachmentRoute>,
}

/// Where the files of a prompt go in the request, and what each one is written as.
///
/// The core appends one value to the array named by `into` for each file the prompt carries, in
/// the order the person attached them, each value being `item` with its `attachment_path` hole
/// filled with the path of the file as the core's grant names it. Nothing else about a file
/// reaches the application: not its name, its type or its bytes. An array that already holds
/// values keeps them, and the files follow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct AttachmentRoute {
    /// The array of the request's parameters the files are appended to, as member names from the
    /// root of `params`. It has no index segment, and the array is one the operation's `params`
    /// already holds, empty or not.
    pub into: FieldPath,
    /// What one file is written as: an object that holds the hole `{"$": "attachment_path"}`
    /// exactly once and no other hole. It is counted against the template's depth and size where
    /// it lands, one level below the array.
    pub item: serde_json::Value,
}

/// The core's operations, as the application's protocol spells them.
///
/// An operation the table does not declare is one the core does not send: the table is closed, and
/// a connector that declares none has the host send nothing of its own to the application.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Operations {
    /// Submit a prompt now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_submit: Option<OperationRoute>,
    /// Queue a prompt behind the turn that is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_queue: Option<OperationRoute>,
    /// Steer the turn that is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_steer: Option<OperationRoute>,
    /// Cancel the turn that is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_cancel: Option<OperationRoute>,
}

/// One declared operation, with its name and the holes its template has to hold.
pub type DeclaredOperation<'a> = (&'static str, &'a OperationRoute, &'static [TemplateHole]);

impl Operations {
    /// Returns each declared operation with its name and the holes it needs.
    #[must_use]
    pub fn declared(&self) -> Vec<DeclaredOperation<'_>> {
        use TemplateHole::{Text, ThreadId, TurnId};
        [
            ("prompt_submit", &self.prompt_submit, &[ThreadId, Text][..]),
            ("prompt_queue", &self.prompt_queue, &[ThreadId, Text][..]),
            (
                "turn_steer",
                &self.turn_steer,
                &[ThreadId, TurnId, Text][..],
            ),
            ("turn_cancel", &self.turn_cancel, &[ThreadId, TurnId][..]),
        ]
        .into_iter()
        .filter_map(|(name, route, holes)| route.as_ref().map(|route| (name, route, holes)))
        .collect()
    }
}

/// A scalar value a request may hold at a place: a string, a boolean or an integer.
///
/// It is written as the JSON value itself. A number with a fraction, a null, an array and an
/// object are not scalars here, and a table that holds one does not read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ConditionValue {
    /// A string.
    Text(String),
    /// A boolean.
    Boolean(bool),
    /// An integer both Rust and JavaScript represent exactly.
    Integer(SafeInt),
}

/// A condition on a request: the place in its message must hold one of some scalar values.
///
/// The place is a [`FieldPath`] from the root of the request's message. The condition is met when
/// the message has a value at that place and the value is equal to one of `values`; a message
/// with nothing at the place does not meet it, and neither does a condition that lists no value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct RequestCondition {
    /// Where the request's message holds the value, from the root of the message.
    pub place: FieldPath,
    /// The values the place may hold; the condition is met when it holds any one of them.
    pub values: Vec<ConditionValue>,
}

/// A request of the terminal whose success reply names the conversation it selected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct SelectionRoute {
    /// The routed method, which travels from the host to the application.
    pub method: MethodName,
    /// Where the success reply names the thread, from the root of the reply.
    pub thread: FieldPath,
    /// The conditions under which the request starts a thread the terminal never shows.
    ///
    /// A request that meets every one of them starts a thread of the application's own, and the
    /// terminal does not select it, so the host does not take the thread the reply names as the
    /// one the terminal is in. An empty list is the earlier meaning: no request is hidden, and
    /// every request this route matches selects the thread its reply names. The member is left
    /// out of a table that states no conditions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_when: Vec<RequestCondition>,
}

/// A message after which the terminal no longer has a thread selected.
///
/// It is a request the terminal sends or a notification the application sends; either way the
/// message names the thread it ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct LeaveRoute {
    /// The routed method.
    pub method: MethodName,
    /// Where the message names the thread, from the root of the message.
    pub thread: FieldPath,
}

/// A notification that says a turn started or ended in one thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TurnRoute {
    /// The routed method, which travels from the application to the host.
    pub method: MethodName,
    /// Where the notification names the thread, from the root of the message.
    pub thread: FieldPath,
    /// Where it names the turn, from the root of the message.
    pub turn: FieldPath,
}

/// A notification that says a request of the application's was answered or cleared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ResolvedRoute {
    /// The routed method, which travels from the application to the host.
    pub method: MethodName,
    /// Where the notification names the request it cleared, from the root of the message.
    pub request_id: FieldPath,
}

/// A notification that reports one completed item of the application's with its whole text, among
/// which are the agent's own words.
///
/// Every place is in the notification's parameters. `when` picks the agent's message among the
/// kinds of item the method reports, by the conditions of a request that a table already has: the
/// method also reports a person's message, a command's output, a reasoning item and a tool's
/// result, and only an item that meets every condition is the agent's words. No text is joined from
/// parts: a table that routes only the parts of a message states no such route and gives no words.
/// The publisher of a qualified table is trusted to say which place holds the agent's words: a
/// signature shows where the table came from, not what a place means.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct AgentMessageRoute {
    /// The routed method, which travels from the application to the host.
    pub method: MethodName,
    /// The conditions that make a reported item the agent's message. An empty list picks every
    /// item the method reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<RequestCondition>,
    /// Where the notification names the thread the item belongs to, from the root of the message.
    pub thread: FieldPath,
    /// Where it names the application's own identifier for the item, from the root of the
    /// message.
    pub message: FieldPath,
    /// Where it holds the item's whole text, from the root of the message.
    pub text: FieldPath,
}

/// What the host reads out of a backend's stream to know which conversation and turn the
/// terminal is in.
///
/// Nothing here lets a package say what happened: each route names a method the table routes and
/// the place in its message that names a thread, a turn or a request, and the host reads those
/// places itself. A conversation is never taken from matching prompt text and timestamps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Observation {
    /// The terminal's requests whose success reply names the thread it selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selections: Vec<SelectionRoute>,
    /// The messages after which the terminal has no thread selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaves: Vec<LeaveRoute>,
    /// The notification that a turn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started: Option<TurnRoute>,
    /// The notification that a turn ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ended: Option<TurnRoute>,
    /// The notification that a request of the application's was answered or cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_resolved: Option<ResolvedRoute>,
    /// The notification that reports a completed item with its whole text, which carries the
    /// agent's own words.
    ///
    /// The member arrived at SDK 0.1.13: a package that states it declares an `sdk_range` from
    /// that version. A table that does not state it gives no words, as before, and is written with
    /// the same bytes. It is refused in a table that selects no thread or routes no turn start and
    /// end, which binds no thread to read the words of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_message: Option<AgentMessageRoute>,
}

/// Why an answer could not be written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    /// The table declares no decision destination, so it answers nothing.
    #[error("the connector table declares no decision destination")]
    NoDestination,
    /// The request is not one the destination answers.
    #[error("{method} is not a request the connector table's decision destination answers")]
    NotAnswered {
        /// The method the request arrived as, as the wire spells it.
        method: String,
    },
    /// The decision is not one the destination maps.
    #[error("{decision} is not a decision the connector table maps to an upstream value")]
    UnknownDecision {
        /// The decision that was asked for.
        decision: ParameterName,
    },
    /// The identifier is not a string or a number, so it is not one a request carried.
    #[error("a request identifier is a string or a number")]
    RequestId,
    /// The table cannot write this answer.
    #[error("the connector table cannot write this answer: {detail}")]
    Unwritable {
        /// What stopped it.
        detail: String,
    },
}

/// Why an event could not be written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// The table does not route the method from the host to the application.
    #[error("{method} is not routed from the host to the application")]
    NotRouted {
        /// The method that was asked for.
        method: MethodName,
    },
    /// The table cannot write this event.
    #[error("the connector table cannot write this event: {detail}")]
    Unwritable {
        /// What stopped it.
        detail: String,
    },
}

/// The connector manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ConnectorManifest {
    /// The manifest format version.
    pub manifest_version: u32,
    /// The package this table belongs to.
    pub plugin_id: PluginId,
    /// The upstream protocol this table is qualified against.
    pub protocol: ProtocolPin,
    /// How the broker reaches the upstream.
    pub transport: BrokerTransport,
    /// How messages are separated.
    pub framing: Framing,
    /// Where a request carries its identifier.
    pub request_id_path: FieldPath,
    /// Where a message names its method.
    pub method_path: FieldPath,
    /// How a response is matched to its request.
    pub response_correlation: ResponseCorrelation,
    /// The members a message is read by beyond its identifier and method, for a table of an
    /// application server a native terminal speaks to.
    ///
    /// A table for a server that its package's command integration declares states them. A table
    /// that does not leaves the member out, so a connector written before the member existed
    /// reads and hashes exactly as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<MessageMembers>,
    /// The routes.
    pub routes: Vec<Route>,
    /// What each method does.
    pub methods: Vec<MethodClassification>,
    /// Where an answer to a pending approval goes, for a table that answers approvals.
    ///
    /// Null for a table that answers none. Without a destination nothing a package declares can
    /// answer an approval on this connection, whatever trust it is granted.
    pub decision_destination: Nullable<DecisionDestination>,
    /// How an application server reads the answer to an approval it asked, for a table of one.
    ///
    /// A table that does not leaves the member out, so a connector written before the member
    /// existed reads and hashes exactly as it did. It is the other way a table answers
    /// approvals, and a table declares one way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_response: Option<DecisionResponse>,
    /// What the host reads out of the backend's stream to know the terminal's conversation and
    /// turn, for a table of an application server a native terminal speaks to.
    ///
    /// A table that does not leaves the member out, and the host then reads no thread from the
    /// stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<Observation>,
    /// How the application's protocol spells the core's own operations, for a table of an
    /// application server a native terminal speaks to.
    ///
    /// A table that does not leaves the member out, and the host sends no prompt, steer or
    /// cancellation of its own to the application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operations: Option<Operations>,
    /// How the forwarder reads the hook payload of the application's bridge: where the event and
    /// the session are, which event names report which of six things, and where the members a
    /// report carries are.
    ///
    /// A table that does not state it leaves the member out, and a bridge's forwarder then reads the
    /// payload as Claude Code writes it, so a connector written before the member existed reads and
    /// hashes exactly as it did. A package that states it declares an `sdk_range` from SDK 0.1.8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_events: Option<crate::hook_events::HookEvents>,
    /// Where the files of the package's native bridge are placed under the account's home, and the
    /// closed shape of each: the application's directory, the folder in it that holds one folder
    /// for each plugin, and the files each holds.
    ///
    /// A table that does not state it leaves the member out, and the host places the bridge by the
    /// layout it holds for the application's label, so a connector written before the member
    /// existed reads and hashes exactly as it did. A package that states it declares an
    /// `sdk_range` from SDK 0.1.9, and the installation statement the owner confirms says what the
    /// host checks of the files and what it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<crate::placement::Placement>,
    /// The environment variables the package's command integration sets, each by exact name and
    /// value with the reason a reviewer reads, under the rules the package contract publishes as
    /// `command_integration.launch_variable_rules`.
    ///
    /// A table that does not state it leaves the member out, so a connector written before the
    /// member existed reads and hashes exactly as it did; its integration may then set a pair of
    /// the contract's `command_integration.permitted_variables` without declaring it, only where
    /// its `sdk_range` is written in release versions only and admits an SDK version before the
    /// member arrived. A package that states it declares an `sdk_range` written in release
    /// versions only that admits no SDK version before the one the contract's `arrivals` table
    /// lists for this member, and the statement the owner confirms says that every program the
    /// command starts gets the variables too, unless the command removes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_variables: Option<Vec<crate::launch_variables::LaunchVariable>>,
    /// What the table pins about the package's agent when the host starts it in ACP mode: the
    /// protocol version it is qualified for, its dialect, the tool kinds a person may allow once
    /// and the prompt prefixes that are refused.
    ///
    /// A table that does not state it leaves the member out, and the host starts no agent of the
    /// package in ACP mode from it. A package that states it declares an `sdk_range` written in
    /// release versions only that admits no SDK version before the one the contract's `arrivals`
    /// table lists for this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<crate::acp::AcpMember>,
    /// Slash commands for the qualified build, in display order. From SDK 0.1.14,
    /// list 1 to 64 commands in at most 65,536 bytes of compact JSON or omit this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        with = "Vec<crate::terminal_commands::TerminalCommand>",
        length(min = 1, max = 64)
    )]
    pub terminal_commands: Option<Vec<crate::terminal_commands::TerminalCommand>>,
    /// Whether the connector has a tested volatile forwarding mode.
    ///
    /// Without one it is not a resilient managed gateway, so this host serves no gateway for it:
    /// a launch of its application runs as typed, and its unchanged terminal integration is the
    /// supported path on receipt-storage failure. The manifest says so rather than letting a
    /// reader assume otherwise.
    pub volatile_forwarding: bool,
    /// What the publisher says about the qualification behind this table.
    pub qualification_note: Nullable<Summary>,
}

// A derived struct also accepts positional arrays. Pass only maps to the derived
// reader so that every accepted member has the same key the arrival check reads.
impl<'de> Deserialize<'de> for ConnectorManifest {
    fn deserialize<D: serde::Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(remote = "ConnectorManifest", deny_unknown_fields)]
        struct Fields {
            manifest_version: u32,
            plugin_id: PluginId,
            protocol: ProtocolPin,
            transport: BrokerTransport,
            framing: Framing,
            request_id_path: FieldPath,
            method_path: FieldPath,
            response_correlation: ResponseCorrelation,
            messages: Option<MessageMembers>,
            routes: Vec<Route>,
            methods: Vec<MethodClassification>,
            decision_destination: Nullable<DecisionDestination>,
            decision_response: Option<DecisionResponse>,
            observation: Option<Observation>,
            operations: Option<Operations>,
            hook_events: Option<crate::hook_events::HookEvents>,
            placement: Option<crate::placement::Placement>,
            launch_variables: Option<Vec<crate::launch_variables::LaunchVariable>>,
            acp: Option<crate::acp::AcpMember>,
            #[serde(default, deserialize_with = "crate::terminal_commands::read_list")]
            terminal_commands: Option<Vec<crate::terminal_commands::TerminalCommand>>,
            volatile_forwarding: bool,
            qualification_note: Nullable<Summary>,
        }

        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = ConnectorManifest;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a connector object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                Fields::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        reader.deserialize_map(Object)
    }
}

impl ConnectorManifest {
    /// The manifest format version this crate reads and writes.
    pub const CURRENT_VERSION: u32 = 1;

    /// Returns what the table says a method does.
    ///
    /// A method the table does not list is [`MethodClass::UNCLASSIFIED`], which is
    /// [`MethodClass::Mutation`]. There is no manifest field that changes this.
    #[must_use]
    pub fn classify(&self, method: &MethodName) -> MethodClass {
        self.methods
            .iter()
            .find(|entry| &entry.method == method)
            .map_or(MethodClass::UNCLASSIFIED, |entry| entry.class)
    }

    /// Returns true when the table answers approvals, in either of the two ways.
    #[must_use]
    pub fn answers_approvals(&self) -> bool {
        self.decision_destination.is_present() || self.decision_response.is_some()
    }

    /// Returns the routed methods whose requests are approvals a person decides.
    #[must_use]
    pub fn approval_methods(&self) -> Vec<&MethodName> {
        if let Some(destination) = self.decision_destination.as_ref() {
            return vec![&destination.answers];
        }
        self.decision_response
            .as_ref()
            .map(|response| response.answers.iter().collect())
            .unwrap_or_default()
    }

    /// Returns every decision the table maps to a value the application reads, in the table's
    /// order, whichever way it answers.
    #[must_use]
    pub fn decisions(&self) -> &[DecisionValue] {
        if let Some(destination) = self.decision_destination.as_ref() {
            return &destination.decisions;
        }
        self.decision_response
            .as_ref()
            .map_or(&[], |response| response.decisions.as_slice())
    }

    /// Returns the route for a wire method name.
    #[must_use]
    pub fn route_for_wire_name(&self, wire_name: &str) -> Option<&Route> {
        self.routes
            .iter()
            .find(|route| route.wire_name == wire_name)
    }

    /// Writes the answer to one pending request.
    ///
    /// The pending request is named by what the table read from it when it arrived: its method as
    /// the wire spells it, and its identifier at [`Self::request_id_path`]. A request of any method
    /// other than the one the destination answers gets no answer from it.
    ///
    /// The answer is the destination's method as the wire spells it, at the table's method path,
    /// with the request's identifier, written back exactly, at the destination's identifier path and
    /// the upstream's value for the decision at its decision path. Nothing else goes in.
    ///
    /// # Errors
    ///
    /// Returns [`AnswerError::NoDestination`] when the table answers nothing,
    /// [`AnswerError::NotAnswered`] for a request of another method, [`AnswerError::UnknownDecision`]
    /// for a decision the mapping does not list, [`AnswerError::RequestId`] for an identifier that
    /// is not a string or a number, and [`AnswerError::Unwritable`] for a table validation refuses:
    /// an unrouted destination method, a path with an index segment, or two paths that meet.
    pub fn answer(
        &self,
        request_method: &str,
        request_id: &serde_json::Value,
        decision: &ParameterName,
    ) -> Result<serde_json::Value, AnswerError> {
        let destination = self
            .decision_destination
            .as_ref()
            .ok_or(AnswerError::NoDestination)?;
        let answered = self
            .route_for_wire_name(request_method)
            .is_some_and(|route| {
                route.method == destination.answers
                    && route.direction != RouteDirection::HostToUpstream
            });
        if !answered {
            return Err(AnswerError::NotAnswered {
                method: request_method.to_owned(),
            });
        }
        let value =
            destination
                .value_for(decision)
                .ok_or_else(|| AnswerError::UnknownDecision {
                    decision: decision.clone(),
                })?;
        if !(request_id.is_string() || request_id.is_number()) {
            return Err(AnswerError::RequestId);
        }
        let route = self
            .route_toward_application(&destination.method)
            .ok_or_else(|| AnswerError::Unwritable {
                detail: format!(
                    "{} is not routed from the host to the application",
                    destination.method
                ),
            })?;
        let unwritable = |detail| AnswerError::Unwritable { detail };
        let mut answer = serde_json::Value::Object(serde_json::Map::new());
        write_member(
            &mut answer,
            &self.method_path,
            serde_json::Value::String(route.wire_name.clone()),
        )
        .map_err(unwritable)?;
        write_member(
            &mut answer,
            &destination.request_id_path,
            request_id.clone(),
        )
        .map_err(unwritable)?;
        write_member(
            &mut answer,
            &destination.decision_path,
            serde_json::Value::String(value.to_owned()),
        )
        .map_err(unwritable)?;
        Ok(answer)
    }

    /// Writes one event the host sends to the application.
    ///
    /// An event is a message with no identifier and no reply: the table's method path carries the
    /// routed method as the wire spells it, and each member goes at its own path with its value as
    /// given. Nothing else goes in. The method must be one the table routes from the host to the
    /// application. A member cannot take the place of the method, the table's request-identifier
    /// path or another member, and none goes inside a value that another member gives, so the event
    /// is the table's own method with the values the caller supplied and carries no identifier.
    ///
    /// Every refusal of a member depends on the paths alone, never on the values, and the package
    /// check refuses a binding by the same overlap rule. A caller that has the paths in hand can
    /// therefore learn whether the table can write its event by writing it once with empty values.
    ///
    /// # Errors
    ///
    /// Returns [`EventError::NotRouted`] when the table does not route the method from the host to
    /// the application, and [`EventError::Unwritable`] for a member the table cannot write: a path
    /// with no segments or an index segment, a place that is written twice, a place inside a value
    /// that is already written, the place of the method, a member that meets another member, and a
    /// member that meets the table's request-identifier path.
    pub fn event(
        &self,
        method: &MethodName,
        members: &[(&FieldPath, serde_json::Value)],
    ) -> Result<serde_json::Value, EventError> {
        let route = self
            .route_toward_application(method)
            .ok_or_else(|| EventError::NotRouted {
                method: method.clone(),
            })?;
        let unwritable = |detail| EventError::Unwritable { detail };
        let mut event = serde_json::Value::Object(serde_json::Map::new());
        write_member(
            &mut event,
            &self.method_path,
            serde_json::Value::String(route.wire_name.clone()),
        )
        .map_err(unwritable)?;
        for (path, value) in members {
            write_member(&mut event, path, value.clone()).map_err(unwritable)?;
        }
        // The writer refuses every member that meets the method, which it wrote first as text. It
        // does not know the identifier's place, and it writes into an object that an earlier
        // member gave, so those two are refused by path, as the package check refuses them for
        // bindings.
        for (index, (path, _)) in members.iter().enumerate() {
            if paths_overlap(path, &self.request_id_path) {
                return Err(unwritable(
                    "an event has no identifier, and a member meets the table's identifier path"
                        .to_owned(),
                ));
            }
            if members[index + 1..]
                .iter()
                .any(|(other, _)| paths_overlap(path, other))
            {
                return Err(unwritable(
                    "two members meet, so one would be written inside the other".to_owned(),
                ));
            }
        }
        Ok(event)
    }

    /// Returns the route of a method that the host may send to the application.
    fn route_toward_application(&self, method: &MethodName) -> Option<&Route> {
        self.routes
            .iter()
            .find(|route| route.method == *method)
            .filter(|route| route.direction != RouteDirection::UpstreamToHost)
    }
}

/// Writes one value at a path of member names, building the objects on the way.
///
/// A path that ends at a value already written, that goes through a written value that is not an
/// object, or that names an array element, is refused: a message is built from nothing, so an
/// index would leave the other elements to be invented, and a second write to one place would
/// leave the first value unsent. The error is what stopped it.
fn write_member(
    root: &mut serde_json::Value,
    path: &FieldPath,
    value: serde_json::Value,
) -> Result<(), String> {
    let Some((last, parents)) = path.segments.split_last() else {
        return Err("a field path with no segments names nothing".to_owned());
    };
    let member = |segment: &FieldSegment| match segment {
        FieldSegment::Member { name } => Ok(name.clone()),
        FieldSegment::Index { index } => Err(format!(
            "a message is built from members, and the path names element {index}"
        )),
    };
    let mut current = root;
    for segment in parents {
        let name = member(segment)?;
        let object = current
            .as_object_mut()
            .ok_or_else(|| format!("{name} is inside a value the message already holds"))?;
        current = object
            .entry(name)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    }
    let name = member(last)?;
    let object = current
        .as_object_mut()
        .ok_or_else(|| format!("{name} is inside a value the message already holds"))?;
    if object.contains_key(&name) {
        return Err(format!("two paths write {name}"));
    }
    object.insert(name, value);
    Ok(())
}

/// Returns true when two field paths cannot both be written into one message.
///
/// Two paths conflict when they name the same field, when one is inside the other, or when they
/// disagree about what a shared prefix is. `params.0` and `params.name` need `params` to be both an
/// array and an object, so writing both is not a thing a broker can do, and the package check and
/// the event writer both say so rather than leaving it to find out.
pub(crate) fn paths_overlap(left: &FieldPath, right: &FieldPath) -> bool {
    for (one, other) in left.segments.iter().zip(&right.segments) {
        if one == other {
            continue;
        }
        return matches!(
            (one, other),
            (FieldSegment::Member { .. }, FieldSegment::Index { .. })
                | (FieldSegment::Index { .. }, FieldSegment::Member { .. })
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(name: &str) -> MethodName {
        MethodName::new(name).expect("valid method name")
    }

    fn manifest() -> ConnectorManifest {
        ConnectorManifest {
            manifest_version: 1,
            plugin_id: PluginId::new("kalareach/example").expect("valid plugin id"),
            protocol: ProtocolPin {
                name: "example-rpc".to_owned(),
                qualified_range: VersionRange::parse(">=1.0, <2.0").expect("valid range"),
                tested_version: PackageVersion::parse("1.3.0").expect("valid version"),
            },
            transport: BrokerTransport::Stdio,
            framing: Framing::LineDelimitedJson {
                max_message_bytes: U64::new(1_048_576),
            },
            request_id_path: FieldPath {
                segments: vec![FieldSegment::Member {
                    name: "id".to_owned(),
                }],
            },
            method_path: FieldPath {
                segments: vec![FieldSegment::Member {
                    name: "method".to_owned(),
                }],
            },
            response_correlation: ResponseCorrelation::MatchingId {
                id_path: FieldPath {
                    segments: vec![FieldSegment::Member {
                        name: "id".to_owned(),
                    }],
                },
            },
            messages: None,
            routes: vec![Route {
                method: method("status.read"),
                wire_name: "status/read".to_owned(),
                direction: RouteDirection::HostToUpstream,
            }],
            methods: vec![
                MethodClassification {
                    method: method("status.read"),
                    class: MethodClass::Observation,
                    evidence: Summary::new("Returns the current turn state and nothing else")
                        .expect("valid summary"),
                },
                MethodClassification {
                    method: method("file.write"),
                    class: MethodClass::Mutation,
                    evidence: Summary::new("Writes to the workspace").expect("valid summary"),
                },
            ],
            decision_destination: Nullable(None),
            decision_response: None,
            observation: None,
            operations: None,
            hook_events: None,
            placement: None,
            launch_variables: None,
            acp: None,
            terminal_commands: None,
            volatile_forwarding: false,
            qualification_note: Nullable(None),
        }
    }

    #[test]
    fn an_unclassified_method_is_a_mutation() {
        let manifest = manifest();
        assert_eq!(
            manifest.classify(&method("never.listed")),
            MethodClass::Mutation
        );
        assert_eq!(MethodClass::UNCLASSIFIED, MethodClass::Mutation);
    }

    #[test]
    fn the_table_answers_for_the_methods_it_lists() {
        let manifest = manifest();
        assert_eq!(
            manifest.classify(&method("status.read")),
            MethodClass::Observation
        );
        assert_eq!(
            manifest.classify(&method("file.write")),
            MethodClass::Mutation
        );
    }

    #[test]
    fn a_route_is_found_by_its_wire_spelling() {
        let manifest = manifest();
        let route = manifest
            .route_for_wire_name("status/read")
            .expect("the route is listed");
        assert_eq!(route.direction, RouteDirection::HostToUpstream);
        assert!(manifest.route_for_wire_name("status.read").is_none());
    }

    fn member_path(names: &[&str]) -> FieldPath {
        FieldPath {
            segments: names
                .iter()
                .map(|name| FieldSegment::Member {
                    name: (*name).to_owned(),
                })
                .collect(),
        }
    }

    fn decision(text: &str) -> ParameterName {
        ParameterName::new(text).expect("valid decision")
    }

    /// The wire method of the Channels surface's relayed tool approval.
    const PERMISSION_REQUEST: &str = "notifications/claude/channel/permission_request";

    /// Reads a path out of a message, as the table reads a frame.
    fn read<'a>(message: &'a serde_json::Value, path: &FieldPath) -> Option<&'a serde_json::Value> {
        path.segments
            .iter()
            .try_fold(message, |value, segment| match segment {
                FieldSegment::Member { name } => value.get(name),
                FieldSegment::Index { index } => value.get(*index as usize),
            })
    }

    /// The Channels surface's three notifications, with the permission answer as its destination.
    fn channels() -> ConnectorManifest {
        let route = |name: &str, wire: &str, direction| Route {
            method: method(name),
            wire_name: wire.to_owned(),
            direction,
        };
        let classified = |name: &str| MethodClassification {
            method: method(name),
            class: MethodClass::Mutation,
            evidence: Summary::new("Answering it runs or refuses a tool call").expect("valid"),
        };
        ConnectorManifest {
            request_id_path: member_path(&["params", "request_id"]),
            response_correlation: ResponseCorrelation::MatchingId {
                id_path: member_path(&["params", "request_id"]),
            },
            routes: vec![
                route(
                    "channel.event",
                    "notifications/claude/channel",
                    RouteDirection::HostToUpstream,
                ),
                route(
                    "channel.permission-request",
                    "notifications/claude/channel/permission_request",
                    RouteDirection::UpstreamToHost,
                ),
                route(
                    "channel.permission",
                    "notifications/claude/channel/permission",
                    RouteDirection::HostToUpstream,
                ),
            ],
            methods: vec![
                classified("channel.event"),
                classified("channel.permission-request"),
                classified("channel.permission"),
            ],
            decision_destination: Nullable::some(DecisionDestination {
                answers: method("channel.permission-request"),
                method: method("channel.permission"),
                request_id_path: member_path(&["params", "request_id"]),
                decision_path: member_path(&["params", "behavior"]),
                decisions: vec![
                    DecisionValue {
                        decision: decision("allow"),
                        value: "allow".to_owned(),
                    },
                    DecisionValue {
                        decision: decision("deny"),
                        value: "deny".to_owned(),
                    },
                ],
            }),
            ..manifest()
        }
    }

    /// KR-REQ-12.18 and KR-REQ-11.34: the table alone writes the answer, from the decision and
    /// the pending request's own identifier, with no component on the path. It is byte for byte
    /// the answer the upstream reads.
    #[test]
    fn kr_req_12_18_the_table_writes_an_answer_from_a_decision_and_the_exact_request() {
        let table = channels();
        assert_eq!(
            table
                .answer(
                    PERMISSION_REQUEST,
                    &serde_json::json!("abcde"),
                    &decision("allow")
                )
                .expect("an answer"),
            serde_json::json!({
                "method": "notifications/claude/channel/permission",
                "params": {"request_id": "abcde", "behavior": "allow"}
            })
        );
        assert_eq!(
            table
                .answer(
                    PERMISSION_REQUEST,
                    &serde_json::json!("fghij"),
                    &decision("deny")
                )
                .expect("an answer"),
            serde_json::json!({
                "method": "notifications/claude/channel/permission",
                "params": {"request_id": "fghij", "behavior": "deny"}
            })
        );
        // A numeric identifier goes back as the number it was.
        assert_eq!(
            table
                .answer(
                    PERMISSION_REQUEST,
                    &serde_json::json!(11),
                    &decision("allow")
                )
                .expect("an answer")["params"]["request_id"],
            serde_json::json!(11)
        );
    }

    /// KR-REQ-12.18: the table reads its own answer back as the answer to the request: the wire
    /// method routes to the destination's method, travelling to the application as a mutation, and
    /// the identifier is where the table matches a response to its request.
    #[test]
    fn kr_req_12_18_the_table_reads_its_answer_back_as_the_answer_to_that_request() {
        let table = channels();
        let answer = table
            .answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("deny"),
            )
            .expect("an answer");
        let wire = read(&answer, &table.method_path)
            .and_then(serde_json::Value::as_str)
            .expect("the answer names its method where the table reads one");
        let route = table
            .route_for_wire_name(wire)
            .expect("the table routes the answer");
        assert_eq!(route.method, method("channel.permission"));
        assert_eq!(route.direction, RouteDirection::HostToUpstream);
        assert_eq!(table.classify(&route.method), MethodClass::Mutation);
        let ResponseCorrelation::MatchingId { id_path } = &table.response_correlation else {
            panic!("the table matches responses by identifier");
        };
        assert_eq!(read(&answer, id_path), Some(&serde_json::json!("abcde")));
        let destination = table.decision_destination.as_ref().expect("a destination");
        assert_eq!(
            read(&answer, &destination.decision_path),
            Some(&serde_json::json!("deny"))
        );
    }

    /// KR-REQ-12.18: a destination answers only the requests of the method it names. A message
    /// the table routes the other way, or one it does not route at all, gets no answer from it.
    #[test]
    fn kr_req_12_18_only_the_named_request_is_answered() {
        let table = channels();
        for other in [
            "notifications/claude/channel",
            "notifications/claude/channel/permission",
            "tools/call",
        ] {
            assert_eq!(
                table.answer(other, &serde_json::json!("abcde"), &decision("allow")),
                Err(AnswerError::NotAnswered {
                    method: other.to_owned()
                }),
                "{other} was answered"
            );
        }
    }

    /// KR-REQ-12.18: a decision the table does not map is refused rather than written, and so is
    /// an identifier no request could have carried. Nothing falls through as some other message.
    #[test]
    fn kr_req_12_18_an_unmatched_decision_or_identifier_is_refused() {
        let table = channels();
        assert_eq!(
            table.answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("allow-always")
            ),
            Err(AnswerError::UnknownDecision {
                decision: decision("allow-always")
            })
        );
        for identifier in [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!({"request_id": "abcde"}),
            serde_json::json!(["abcde"]),
        ] {
            assert_eq!(
                table.answer(PERMISSION_REQUEST, &identifier, &decision("allow")),
                Err(AnswerError::RequestId),
                "{identifier} was written as an identifier"
            );
        }
        assert_eq!(
            manifest().answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("allow")
            ),
            Err(AnswerError::NoDestination)
        );
    }

    /// The value written is the upstream's, from the mapping, never the decision's own name.
    #[test]
    fn the_value_written_is_the_upstreams_own() {
        let mut table = channels();
        let destination = table
            .decision_destination
            .0
            .as_mut()
            .expect("a destination");
        destination.decisions = vec![DecisionValue {
            decision: decision("approve"),
            value: "acceptForSession".to_owned(),
        }];
        assert_eq!(
            table
                .answer(
                    PERMISSION_REQUEST,
                    &serde_json::json!("abcde"),
                    &decision("approve")
                )
                .expect("an answer")["params"]["behavior"],
            serde_json::json!("acceptForSession")
        );
    }

    /// A destination whose paths an answer cannot be built from is refused when it is written.
    #[test]
    fn an_answer_is_built_from_members_and_writes_each_place_once() {
        let mut indexed = channels();
        indexed
            .decision_destination
            .0
            .as_mut()
            .expect("a destination")
            .decision_path = FieldPath {
            segments: vec![
                FieldSegment::Member {
                    name: "params".to_owned(),
                },
                FieldSegment::Index { index: 0 },
            ],
        };
        assert!(matches!(
            indexed.answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("allow")
            ),
            Err(AnswerError::Unwritable { .. })
        ));

        let mut colliding = channels();
        colliding
            .decision_destination
            .0
            .as_mut()
            .expect("a destination")
            .decision_path = member_path(&["params", "request_id"]);
        assert!(matches!(
            colliding.answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("allow")
            ),
            Err(AnswerError::Unwritable { .. })
        ));

        let mut inside = channels();
        inside
            .decision_destination
            .0
            .as_mut()
            .expect("a destination")
            .decision_path = member_path(&["params", "request_id", "behavior"]);
        assert!(matches!(
            inside.answer(
                PERMISSION_REQUEST,
                &serde_json::json!("abcde"),
                &decision("allow")
            ),
            Err(AnswerError::Unwritable { .. })
        ));
    }

    /// The member is always present: null says the table answers nothing, and a table that
    /// leaves it out is refused rather than read as answering nothing.
    #[test]
    fn a_table_says_whether_it_answers_approvals() {
        let text = serde_json::to_value(channels()).expect("serialisable");
        assert_eq!(
            serde_json::from_value::<ConnectorManifest>(text.clone()).expect("reads back"),
            channels()
        );
        let mut none = text.clone();
        none["decision_destination"] = serde_json::Value::Null;
        assert!(
            !serde_json::from_value::<ConnectorManifest>(none)
                .expect("null reads")
                .decision_destination
                .is_present()
        );
        let mut absent = text.clone();
        absent
            .as_object_mut()
            .expect("an object")
            .remove("decision_destination");
        assert!(serde_json::from_value::<ConnectorManifest>(absent).is_err());
        let mut extra = text;
        extra["decision_destination"]["label"] = serde_json::json!("Answer");
        assert!(serde_json::from_value::<ConnectorManifest>(extra).is_err());
    }

    #[test]
    fn the_manifest_cannot_name_a_process_or_a_url() {
        // A transport is a kind, not a target. There is no field for a command line, an
        // executable path or an address, so a connector cannot describe one.
        let value = serde_json::to_value(manifest()).expect("serialisable");
        let text = value.to_string();
        for forbidden in ["command", "argv", "url", "endpoint", "executable", "path"] {
            assert!(
                !text.contains(&format!("\"{forbidden}\"")),
                "the manifest carries a {forbidden} field"
            );
        }
        let with_url = serde_json::json!({
            "manifest_version": 1,
            "plugin_id": "kalareach/example",
            "url": "https://example.test"
        });
        assert!(serde_json::from_value::<ConnectorManifest>(with_url).is_err());
    }
}
