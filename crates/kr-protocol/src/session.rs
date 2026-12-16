//! Session lifecycle types and the parameters of the session method group.
//!
//! Section 7 fixes the lifecycle as `creating -> live -> closing -> closed`. A live session may
//! have no attachments at all; presentation is not existence. Closure is a state with a durable
//! record, not the absence of a row: a closed session still answers `session.read` with its
//! closure record rather than starting anything.

use core::fmt;
use core::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};

use crate::identity::{DesktopBinding, ProcessStartIdentity, WorkerProfile};
use crate::ids::{EnvironmentId, GrantId, SessionEpoch, SessionId};
use crate::rights::ActionRight;
use crate::scalars::{CanonicalSet, Nullable, TimestampMs, U64};

/// The local alias a person types instead of a session UUID.
///
/// Display numbers are allocated in increasing order within one environment and are never reused,
/// so a number that named a closed session never names a different one later. The protocol
/// identity remains the UUID; the same number in two environments is ambiguous and the CLI refuses
/// to guess.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct DisplayNumber(pub U64);

impl DisplayNumber {
    /// Wraps a raw number.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(U64::new(value))
    }

    /// Returns the raw number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for DisplayNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl FromStr for DisplayNumber {
    type Err = core::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<u64>().map(Self::new)
    }
}

impl JsonSchema for DisplayNumber {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "DisplayNumber".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::DisplayNumber".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = U64::json_schema(generator);
        schema.insert(
            "description".to_owned(),
            "A local session alias, allocated in increasing order per environment and never reused."
                .into(),
        );
        schema
    }
}

/// The session lifecycle of section 7.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// The controller has reserved the session and the worker has not yet reported a live shell.
    Creating,
    /// The root shell is running. The session may have no attachments.
    Live,
    /// Closure has begun: input is rejected and owned processes are being stopped.
    Closing,
    /// Closure has finished and the closure record is final.
    Closed,
}

impl SessionState {
    /// Every state, in lifecycle order.
    pub const ALL: &'static [Self] = &[Self::Creating, Self::Live, Self::Closing, Self::Closed];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Live => "live",
            Self::Closing => "closing",
            Self::Closed => "closed",
        }
    }

    /// Returns the states this state may move to.
    #[must_use]
    pub const fn permitted_transitions(self) -> &'static [Self] {
        match self {
            Self::Creating => &[Self::Live, Self::Closing, Self::Closed],
            Self::Live => &[Self::Closing],
            Self::Closing => &[Self::Closed],
            Self::Closed => &[],
        }
    }

    /// Returns true when moving from this state to `next` is permitted.
    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        self.permitted_transitions().contains(&next)
    }

    /// Returns true when the session still owns a running worker.
    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Creating | Self::Live | Self::Closing)
    }

    /// Returns true when the session accepts input.
    #[must_use]
    pub const fn accepts_input(self) -> bool {
        matches!(self, Self::Live)
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// How the root shell is integrated.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ShellMode {
    /// A KalaReach-qualified shell package with the reader mailbox, the pre-EOF hook and the
    /// fenced launch transaction.
    Managed,
    /// An explicitly selected stock shell. Create, attach, detach, close, transfer and terminal
    /// presentation all work. Empty-prompt Ctrl-D, fenced `shell.launch` and authoritative
    /// editor-buffer observation do not: Ctrl-D follows the shell's own behaviour and can close
    /// the session, and `kr detach` remains available.
    NativeCompat,
}

impl ShellMode {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::NativeCompat => "native_compat",
        }
    }

    /// Returns the mode a stable wire string names.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "managed" => Some(Self::Managed),
            "native_compat" => Some(Self::NativeCompat),
            _ => None,
        }
    }

    /// Returns true when the mode claims the managed empty-prompt Ctrl-D and fenced launch.
    #[must_use]
    pub const fn claims_managed_editor(self) -> bool {
        matches!(self, Self::Managed)
    }
}

impl fmt::Display for ShellMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Whether a root shell reads the user's login startup as well as its interactive startup.
///
/// Section 7 states the platform defaults: macOS runs normal login startup, including any path
/// changes it makes, and Linux does not unless a profile asks for it. That is a property of the
/// session being created rather than of the shell package, so it travels with the create request.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ShellStartup {
    /// Whatever the host platform does when nothing asks otherwise.
    #[default]
    HostDefault,
    /// The interactive startup only.
    Interactive,
    /// The login startup as well.
    Login,
}

impl ShellStartup {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostDefault => "host_default",
            Self::Interactive => "interactive",
            Self::Login => "login",
        }
    }
}

/// The most command integration entries one session carries: every one the configuration turns on,
/// then as many that are off as there is room for.
pub const MAX_COMMAND_INTEGRATION_ENTRIES: usize = 128;

/// The most bytes of flags one session's command integration entries carry together.
///
/// A package may declare sixteen flags of four kilobytes each, and a session's entries travel in
/// its launch specification and in every `session.read` answer, each one control frame beside
/// the rest of the session. Past this bound the host launches the session without the largest of
/// the integrations the configuration turns on, and says which.
pub const MAX_COMMAND_INTEGRATION_FLAG_BYTES: usize = 256 * 1024;

/// One agent's opt-in command integration.
///
/// Section 12: where an agent needs integration flags, an explicitly enabled integration adds them
/// to interactive invocations inside a managed root shell. The command name and the argument
/// vector the person typed are preserved; the flags are added and nothing is removed or reordered.
///
/// The host writes each entry when the session is launched, from the environment's configuration
/// and the release installed then: the package, the command and the flags its verified manifest
/// declares. A launch establishes a backend only while the package that integrates the command is
/// still that package and declares those flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandIntegration {
    /// The installed package whose integration this is.
    pub plugin_id: crate::ids::PluginId,
    /// The command name this integration applies to, as typed.
    pub command: String,
    /// The flags the agent needs, added to an interactive invocation.
    ///
    /// An entry that is off carries none: nothing is added under it.
    pub flags: Vec<String>,
    /// Whether the user has enabled it. A disabled integration changes nothing.
    pub enabled: bool,
}

/// How a session starts its root shell and what may be launched inside it.
///
/// Section 23 lists the launch profile among `shell.launch`'s preconditions, beside the terminal
/// input right, the current input lease, a qualified root editor, an empty prompt behind a fence
/// and the working-directory revision. It is the one of those six that is a decision about the
/// session rather than a fact about the reader, which is why it is fixed when the session is
/// created and read back wherever the session is described.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchProfile {
    /// Which startup files the root shell reads.
    pub startup: ShellStartup,
    /// Whether a host-authorised `shell.launch` may install a command in this session's editor.
    ///
    /// A profile that says no keeps everything else a managed session has: the fence, the
    /// empty-prompt end-of-file gesture and the attributed acceptance. What it refuses is the one
    /// operation that puts text a person did not type into their editor.
    pub fenced_launch: bool,
    /// The opt-in command integrations this session applies to interactive invocations.
    ///
    /// A create request names none: the host fills them from the environment's configuration
    /// when the session is launched, and refuses a request that names one.
    pub command_integrations: Vec<CommandIntegration>,
}

impl Default for LaunchProfile {
    fn default() -> Self {
        Self {
            startup: ShellStartup::HostDefault,
            fenced_launch: true,
            command_integrations: Vec::new(),
        }
    }
}

/// How a new session is presented locally.
///
/// The three are mutually exclusive. `attach` is the default when standard input and output are
/// terminals; otherwise the caller states one.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Presentation {
    /// Create and attach in the calling terminal.
    Attach,
    /// Create and open an installed terminal application running `kr attach`.
    Terminal,
    /// Create without any local terminal attachment.
    Invisible,
}

impl Presentation {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::Terminal => "terminal",
            Self::Invisible => "invisible",
        }
    }
}

/// What the foreground of a session is doing.
///
/// Application state is reported separately from the lifecycle state and from transport
/// reachability; a busy agent and an unreachable client are different facts.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationState {
    /// The root shell is at a prompt.
    ShellReady,
    /// An agent is working.
    AgentBusy,
    /// A foreground application is waiting for input.
    AwaitingInput,
    /// A pending approval is waiting for a decision.
    AwaitingApproval,
}

/// Why a session closed.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ClosureReason {
    /// An authorised `session.close`.
    CloseRequested,
    /// The root shell exited normally, including through its own end-of-file behaviour.
    RootExit,
    /// The root shell was terminated by a signal.
    RootSignal,
    /// The root shell never started.
    RootLaunchFailed,
    /// The worker process ended without completing closure; the controller recorded the closure.
    WorkerCrash,
    /// The login session a desktop-bound worker was bound to ended.
    DesktopLost,
    /// The host is shutting down.
    HostShutdown,
}

impl ClosureReason {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CloseRequested => "close_requested",
            Self::RootExit => "root_exit",
            Self::RootSignal => "root_signal",
            Self::RootLaunchFailed => "root_launch_failed",
            Self::WorkerCrash => "worker_crash",
            Self::DesktopLost => "desktop_lost",
            Self::HostShutdown => "host_shutdown",
        }
    }
}

/// How completely the closure covered the session's owned processes.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OwnershipCoverage {
    /// Every process the worker owned was accounted for.
    Complete,
    /// One or more owned processes could not be confirmed. The record never claims that every
    /// possible application was discovered.
    Incomplete,
}

/// Whether a result was recorded durably.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Durability {
    /// The result is committed to the durable journal.
    Durable,
    /// The journal was unavailable, so the result used current in-memory authority and identities.
    /// Storage failure must not prevent an authorised stop; the response says so outright.
    Volatile,
}

impl Durability {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Durable => "durable",
            Self::Volatile => "volatile",
        }
    }
}

/// One process the closure terminated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminatedProcess {
    /// The process and its start identity, so a reused identifier is not mistaken for it.
    pub identity: ProcessStartIdentity,
    /// The executable name, for diagnostics.
    pub name: Nullable<String>,
    /// True when the process needed forced termination after the grace period.
    pub forced: bool,
}

/// A resource the session did not take with it.
///
/// Most entries are resources that outlive a session by design, such as a program its owner
/// started outside the session's job. An entry is also how a host says it *could not establish*
/// that something ended: a closure written without a confirmed death names the session's own
/// worker here rather than among the processes it terminated, because the host did not terminate
/// it and cannot say it stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurvivingResource {
    /// What kind of resource it is.
    pub kind: String,
    /// A description for the user.
    pub detail: String,
}

/// The final record of one closed session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClosureRecord {
    /// The session that closed.
    pub session_id: SessionId,
    /// The epoch that closed.
    pub session_epoch: SessionEpoch,
    /// Why it closed.
    pub reason: ClosureReason,
    /// The root shell's exit status, when it exited normally.
    pub root_exit_code: Nullable<U64>,
    /// The signal that terminated the root shell, when one did, named as the platform names it.
    /// The host reports what it was told rather than inventing a number for it.
    pub root_signal: Nullable<String>,
    /// The owned processes the closure terminated, with their start identities.
    pub terminated: Vec<TerminatedProcess>,
    /// Resources known to survive, such as a program its owner started outside the session's job.
    pub surviving: Vec<SurvivingResource>,
    /// Whether every owned process was accounted for.
    pub ownership_coverage: OwnershipCoverage,
    /// Whether the record was written durably.
    pub durability: Durability,
    /// When the session finished closing.
    pub closed_at_ms: TimestampMs,
}

/// What follows a clause kept from a message, or a description of what failed, to say why the rest
/// is not here.
///
/// It is also the detail a paired device is given for a resource that a closure's entry names the
/// host in, which is why it lives beside the closure's constructor: a record is charged for the
/// words the device will receive.
pub const WHY_NOT_SHOWN: &str = "the detail names the host and is not sent to a paired device";

/// The most bytes one free text member of a closure record keeps: an entry's `kind`, `detail` and
/// `name`, and the root's signal.
pub const CLOSURE_TEXT_BYTES: usize = 1_024;

/// The bytes of entries a closure record holds when a worker or the host builds it: three
/// quarters of the largest frame a paired device is sent.
pub const CLOSURE_BUDGET_BYTES: usize = 196_608;

/// The most members one list of a closure record holds, the entry for what was left out included.
/// The codec refuses a list that is longer.
const CLOSURE_LIST_MEMBERS: usize = kr_cbor::Limits::DEFAULT.max_collection_len;

/// The kind of the entry that counts what a closure record does not list.
pub const NOT_LISTED_KIND: &str = "not_listed";

/// Why a closure record leaves entries out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmissionReason {
    /// The record holds a limited number of bytes of entries, so the worker or the host that wrote
    /// it listed the first ones.
    Budget,
    /// The connection a device reads the record on cannot carry it in one frame, so the host
    /// counts the entries instead of listing any.
    Connection,
}

impl OmissionReason {
    const fn words(self) -> &'static str {
        match self {
            Self::Budget => "a closure record has a size limit",
            Self::Connection => "this connection cannot carry the whole record in one frame",
        }
    }
}

/// The words of the entry's detail before each number and before the reason. They do not change
/// with a count ("1 of the ended processes" reads right for every number), so the one reader of the
/// entry reads every count.
const BEFORE_ENDED: &str = "not listed here: ";
const BEFORE_OTHER: &str = " of the ended processes and ";
const BEFORE_REASON: &str = " of the other entries, because ";

/// The entry a closure record carries in place of the entries it does not list.
///
/// It is a [`SurvivingResource`] of kind `not_listed` whose detail is two counts and a reason in
/// fixed words, so no member is added to any type and a reader that does not know the entry takes it
/// as an ordinary one. Only this type writes it and only this type reads it: a reader gets the counts
/// as numbers and never parses text itself, and a `not_listed` entry that does not read back as one
/// of these is an ordinary entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClosureOmission {
    /// The processes the closure terminated and the record does not list.
    pub ended: u64,
    /// The entries of `surviving` the record does not list.
    pub other: u64,
    /// Why they are not listed.
    pub reason: OmissionReason,
}

impl ClosureOmission {
    /// Returns the entry that says this.
    #[must_use]
    pub fn entry(&self) -> SurvivingResource {
        SurvivingResource {
            kind: NOT_LISTED_KIND.to_owned(),
            detail: format!(
                "{BEFORE_ENDED}{}{BEFORE_OTHER}{}{BEFORE_REASON}{}",
                self.ended,
                self.other,
                self.reason.words()
            ),
        }
    }

    /// Reads an entry back, or `None` when it is not exactly what [`ClosureOmission::entry`] writes.
    #[must_use]
    pub fn read(entry: &SurvivingResource) -> Option<Self> {
        if entry.kind != NOT_LISTED_KIND {
            return None;
        }
        let rest = entry.detail.strip_prefix(BEFORE_ENDED)?;
        let (ended, rest) = rest.split_once(BEFORE_OTHER)?;
        let (other, why) = rest.split_once(BEFORE_REASON)?;
        let reason = [OmissionReason::Budget, OmissionReason::Connection]
            .into_iter()
            .find(|reason| reason.words() == why)?;
        Some(Self {
            ended: count_written(ended)?,
            other: count_written(other)?,
            reason,
        })
    }
}

/// A count as [`ClosureOmission::entry`] writes it: decimal digits with no sign and no leading zero.
fn count_written(text: &str) -> Option<u64> {
    let count: u64 = text.parse().ok()?;
    (count.to_string() == text).then_some(count)
}

fn count_of(entries: usize) -> u64 {
    u64::try_from(entries).unwrap_or(u64::MAX)
}

/// The bytes `value` takes in its canonical encoding, headers included.
fn encoded_size<T: Serialize>(value: &T) -> usize {
    kr_cbor::to_canonical_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// `text` held to [`CLOSURE_TEXT_BYTES`]: cut on a character boundary, with `...` where it ends.
fn held_to_the_text_bytes(text: &mut String) {
    if text.len() <= CLOSURE_TEXT_BYTES {
        return;
    }
    let mut end = CLOSURE_TEXT_BYTES - "...".len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("...");
}

/// An entry of `surviving` as a paired device is given it when its detail names the host.
fn as_a_device_is_given(entry: &SurvivingResource) -> SurvivingResource {
    SurvivingResource {
        kind: entry.kind.clone(),
        detail: format!("{}: {WHY_NOT_SHOWN}", entry.kind),
    }
}

/// What an entry of `surviving` costs a record: the larger of its own encoding and its encoding in
/// the form a device is given.
fn charged(entry: &SurvivingResource) -> usize {
    encoded_size(entry).max(encoded_size(&as_a_device_is_given(entry)))
}

/// The longest prefix of `entries` that fits in `left` bytes and `members` entries, which takes
/// the first `always` entries whatever they cost. Returns it with the number of entries left out.
fn prefix_within<T>(
    mut entries: Vec<T>,
    charge: impl Fn(&T) -> usize,
    left: &mut usize,
    members: usize,
    always: usize,
) -> (Vec<T>, usize) {
    let mut kept = 0;
    let mut spent = 0_usize;
    for entry in &entries {
        if kept == members {
            break;
        }
        let total = spent.saturating_add(charge(entry));
        if kept >= always && total > *left {
            break;
        }
        spent = total;
        kept += 1;
    }
    *left = left.saturating_sub(spent);
    let omitted = entries.len() - kept;
    entries.truncate(kept);
    (entries, omitted)
}

impl ClosureRecord {
    /// Returns this record with its two lists held to `budget` bytes, the one place that decides
    /// what a closure record lists.
    ///
    /// Every free text member is cut to [`CLOSURE_TEXT_BYTES`] first. A `surviving` entry is then
    /// charged at the larger of its own encoding and its encoding in the form a paired device is
    /// given, since a device is shown the second whatever the host wrote; a `terminated` entry is
    /// charged at its own. `surviving` is listed first, in the order it was given, then `terminated`,
    /// each as a prefix, and neither takes more than the codec's limit of members, the entry below
    /// included. The first entry of `surviving` is always listed, so a record that left a survivor
    /// out names one. When anything is left out, one entry of kind `not_listed` is added last to
    /// `surviving`; it is not charged.
    ///
    /// `ownership_coverage` and every other member are unchanged: they are the worker's account of
    /// the whole lists, which this does not shorten in what it says.
    ///
    /// It takes whole lists, whose `surviving` does not already end in an entry that counts what is
    /// not listed. Such an entry would be treated as an ordinary survivor and its counts would not
    /// be added to the new entry's. A caller passes the lists it has just built.
    ///
    /// The bounds hold for [`CLOSURE_BUDGET_BYTES`], the budget the worker and the host use. At
    /// that budget the record encodes within the codec's default limits, and as a paired device is
    /// shown it, it is no more than 512 bytes (the entry) and 1,536 bytes (the members other than
    /// the lists) over the budget. They do not hold for every budget. The first survivor is listed
    /// whatever it costs, up to about 2,100 bytes, so a budget below that can be passed by that
    /// entry alone. At a budget much larger than the production one, two lists at the member limit
    /// can hold more items than the codec allows in one record.
    #[must_use]
    pub fn bounded(mut self, budget: usize) -> Self {
        if let Some(signal) = self.root_signal.0.as_mut() {
            held_to_the_text_bytes(signal);
        }
        for process in &mut self.terminated {
            if let Some(name) = process.name.0.as_mut() {
                held_to_the_text_bytes(name);
            }
        }
        for resource in &mut self.surviving {
            held_to_the_text_bytes(&mut resource.kind);
            held_to_the_text_bytes(&mut resource.detail);
        }
        let mut left = budget;
        let (mut surviving, mut other) =
            prefix_within(self.surviving, charged, &mut left, CLOSURE_LIST_MEMBERS, 1);
        let (terminated, ended) = prefix_within(
            self.terminated,
            encoded_size,
            &mut left,
            CLOSURE_LIST_MEMBERS,
            0,
        );
        if ended + other > 0 {
            if surviving.len() == CLOSURE_LIST_MEMBERS {
                surviving.pop();
                other += 1;
            }
            surviving.push(
                ClosureOmission {
                    ended: count_of(ended),
                    other: count_of(other),
                    reason: OmissionReason::Budget,
                }
                .entry(),
            );
        }
        Self {
            terminated,
            surviving,
            ..self
        }
    }

    /// Returns the entry that counts what this record does not list, when it carries one: the last
    /// entry of `surviving`, when it reads as [`ClosureOmission::entry`] writes it.
    #[must_use]
    pub fn omitted(&self) -> Option<ClosureOmission> {
        self.surviving.last().and_then(ClosureOmission::read)
    }

    /// Returns the resources the record lists as having survived: `surviving` without the entry
    /// that counts what is not listed.
    #[must_use]
    pub fn survivors(&self) -> &[SurvivingResource] {
        match self.surviving.split_last() {
            Some((last, listed)) if ClosureOmission::read(last).is_some() => listed,
            _ => &self.surviving,
        }
    }

    /// Whether the session left anything running or unaccounted for, listed or not. Ended
    /// processes that the record does not list are not something it left.
    #[must_use]
    pub fn left_something(&self) -> bool {
        !self.survivors().is_empty() || self.omitted().is_some_and(|omitted| omitted.other > 0)
    }

    /// Returns this record as a paired device is given it when its frame does not fit: both lists
    /// replaced by one entry that counts everything in them, and the root's signal cut.
    ///
    /// Counts the entry already there adds to its own. Nothing else is copied from the lists.
    #[must_use]
    pub fn reduced_for_a_device(&self) -> Self {
        let earlier = self.omitted();
        let mut root_signal = self.root_signal.clone();
        if let Some(signal) = root_signal.0.as_mut() {
            held_to_the_text_bytes(signal);
        }
        Self {
            session_id: self.session_id,
            session_epoch: self.session_epoch,
            reason: self.reason,
            root_exit_code: self.root_exit_code,
            root_signal,
            terminated: Vec::new(),
            surviving: vec![
                ClosureOmission {
                    ended: count_of(self.terminated.len())
                        .saturating_add(earlier.map_or(0, |omitted| omitted.ended)),
                    other: count_of(self.survivors().len())
                        .saturating_add(earlier.map_or(0, |omitted| omitted.other)),
                    reason: OmissionReason::Connection,
                }
                .entry(),
            ],
            ownership_coverage: self.ownership_coverage,
            durability: self.durability,
            closed_at_ms: self.closed_at_ms,
        }
    }

    /// The bytes by which this record's entries grow in the form a paired device is given, headers
    /// included: for each entry, the encoding it has there less its own, where that is more.
    ///
    /// It is an allowance that errs high. It counts every entry in that form, and the door leaves
    /// a detail that does not name the host as it is, so the record shown can grow by less.
    #[must_use]
    pub fn device_extra(&self) -> usize {
        self.surviving
            .iter()
            .map(|entry| {
                encoded_size(&as_a_device_is_given(entry)).saturating_sub(encoded_size(entry))
            })
            .fold(0, usize::saturating_add)
    }
}

/// The event an attach stream ends with when its session closes.
///
/// Its payload is the session's [`ClosureRecord`]. It follows every byte of output the attachment
/// was sent and nothing follows it: the worker sends it to each attachment before it exits, so a
/// client learns how the session ended rather than only that its connection did.
pub const SESSION_CLOSED_EVENT: &str = "session.closed";

/// One environment variable in a create request's snapshot.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentVariable {
    /// The name.
    pub name: String,
    /// The value.
    pub value: String,
}

/// A terminal geometry in columns and rows.
///
/// Every constraint of section 8 is checked by [`Dimensions::validate`] before anything is
/// allocated: 1 to 2,048 columns, 1 to 1,024 rows and at most 262,144 cells, all three at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dimensions {
    /// Columns, from 1 to 2,048.
    pub columns: U64,
    /// Rows, from 1 to 1,024.
    pub rows: U64,
}

/// Maximum columns a session may have.
pub const MAX_COLUMNS: u64 = 2_048;

/// Maximum rows a session may have.
pub const MAX_ROWS: u64 = 1_024;

/// Maximum cells a session may have.
///
/// The independent maxima need not be valid together; all three constraints apply at once.
pub const MAX_CELLS: u64 = 262_144;

/// The default geometry of a session created without a terminal attachment.
pub const INVISIBLE_DEFAULT_DIMENSIONS: Dimensions = Dimensions::new(120, 40);

/// A dimension constraint that a requested geometry violated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DimensionsError {
    /// Columns were zero or above the maximum.
    Columns {
        /// The requested columns.
        requested: u64,
        /// The maximum permitted.
        limit: u64,
    },
    /// Rows were zero or above the maximum.
    Rows {
        /// The requested rows.
        requested: u64,
        /// The maximum permitted.
        limit: u64,
    },
    /// The product of columns and rows exceeded the cell maximum.
    Cells {
        /// The requested cells, computed with checked multiplication.
        requested: u64,
        /// The maximum permitted.
        limit: u64,
    },
}

impl fmt::Display for DimensionsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Columns { requested, limit } => {
                write!(
                    formatter,
                    "columns {requested} must be between 1 and {limit}"
                )
            }
            Self::Rows { requested, limit } => {
                write!(formatter, "rows {requested} must be between 1 and {limit}")
            }
            Self::Cells { requested, limit } => {
                write!(formatter, "cells {requested} must not exceed {limit}")
            }
        }
    }
}

impl std::error::Error for DimensionsError {}

impl Dimensions {
    /// Builds a geometry without checking it.
    #[must_use]
    pub const fn new(columns: u64, rows: u64) -> Self {
        Self {
            columns: U64::new(columns),
            rows: U64::new(rows),
        }
    }

    /// Returns the columns.
    #[must_use]
    pub const fn columns(self) -> u64 {
        self.columns.get()
    }

    /// Returns the rows.
    #[must_use]
    pub const fn rows(self) -> u64 {
        self.rows.get()
    }

    /// Checks the three constraints of section 8 before anything is allocated.
    ///
    /// All three apply at once and the cell count uses checked multiplication, so a geometry that
    /// satisfies the independent maxima can still be rejected.
    ///
    /// # Errors
    ///
    /// Returns the first violated constraint with its limit.
    pub const fn validate(self) -> Result<(), DimensionsError> {
        let columns = self.columns.get();
        let rows = self.rows.get();
        if columns == 0 || columns > MAX_COLUMNS {
            return Err(DimensionsError::Columns {
                requested: columns,
                limit: MAX_COLUMNS,
            });
        }
        if rows == 0 || rows > MAX_ROWS {
            return Err(DimensionsError::Rows {
                requested: rows,
                limit: MAX_ROWS,
            });
        }
        let Some(cells) = columns.checked_mul(rows) else {
            return Err(DimensionsError::Cells {
                requested: u64::MAX,
                limit: MAX_CELLS,
            });
        };
        if cells > MAX_CELLS {
            return Err(DimensionsError::Cells {
                requested: cells,
                limit: MAX_CELLS,
            });
        }
        Ok(())
    }

    /// Returns every constraint this geometry violates, in the order section 8 states them.
    ///
    /// [`Dimensions::validate`] stops at the first, which is what an error carries. A request can
    /// break more than one at a time - too many columns *and* too many cells - and a caller that
    /// wants to tell somebody everything that is wrong with what they asked for reads this.
    #[must_use]
    pub fn violations(self) -> Vec<DimensionsError> {
        let columns = self.columns.get();
        let rows = self.rows.get();
        let mut violated = Vec::new();
        if columns == 0 || columns > MAX_COLUMNS {
            violated.push(DimensionsError::Columns {
                requested: columns,
                limit: MAX_COLUMNS,
            });
        }
        if rows == 0 || rows > MAX_ROWS {
            violated.push(DimensionsError::Rows {
                requested: rows,
                limit: MAX_ROWS,
            });
        }
        // Zero cells break no cell bound, so a zero dimension is reported as the zero it is rather
        // than as a cell count as well.
        if columns > 0 && rows > 0 {
            match columns.checked_mul(rows) {
                Some(cells) if cells <= MAX_CELLS => {}
                Some(cells) => violated.push(DimensionsError::Cells {
                    requested: cells,
                    limit: MAX_CELLS,
                }),
                None => violated.push(DimensionsError::Cells {
                    requested: u64::MAX,
                    limit: MAX_CELLS,
                }),
            }
        }
        violated
    }
}

impl fmt::Display for Dimensions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}x{}", self.columns, self.rows)
    }
}

/// What a client knows about one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    /// The session identity.
    pub session_id: SessionId,
    /// The epoch. Fixed at 1 in this version.
    pub session_epoch: SessionEpoch,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The local alias.
    pub display_number: DisplayNumber,
    /// The lifecycle state.
    pub state: SessionState,
    /// How the root shell is integrated. A `native_compat` session is labelled everywhere it is
    /// reported.
    pub shell_mode: ShellMode,
    /// The executable actually launched as the root shell.
    pub shell_path: String,
    /// The working directory the root shell started in.
    pub cwd: String,
    /// How long the worker's execution context lasts.
    pub worker_profile: WorkerProfile,
    /// The login session a desktop-bound worker is tied to.
    pub desktop: DesktopBinding,
    /// When the session was created.
    pub created_at_ms: TimestampMs,
    /// The current canonical geometry.
    pub dimensions: Dimensions,
    /// How many attachments the session currently has. A live session may have none.
    pub attachment_count: U64,
    /// What the foreground is doing, where the host knows.
    pub application_state: Nullable<ApplicationState>,
    /// The root shell's process identity while the session is running.
    pub root_process: Nullable<ProcessStartIdentity>,
    /// The final record, once the session has closed.
    ///
    /// It is null in the summary of a close answer that carries the record in its own `closure`,
    /// since that answer holds the record once; a worker built before that answer sends it in both
    /// places. A read or a list of sessions carries it.
    pub closure: Nullable<ClosureRecord>,
    /// Where the variables its root shell was started with came from, when its worker said.
    ///
    /// Absent from the wire when absent, as [`SessionCloseResult::session`] is. It is absent for
    /// a summary this host composes from its own records without its worker's description (a
    /// closure with no worker record to read, a worker whose end could not be established, or a
    /// session the registry lists from its rows alone) because those records do not hold it, and
    /// for one a worker of an earlier release described, which wrote no such member. Only that
    /// second reason ends: it goes when no worker of a release that wrote none can still be
    /// running and no journal row of one is still read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_sources: Option<SessionEnvironmentSources>,
    /// What the session's root process is, when it is not an interactive shell.
    ///
    /// Absent from the wire for the shell every ordinary session starts, so a summary of one is
    /// byte for byte what a release that wrote no such member reads. A workflow node that runs a
    /// command makes its session's root that command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<SessionRoot>,
    /// The name of the application in the session's foreground, as a person recognises it.
    ///
    /// Absent from the wire when the worker knows no application, which is every session at a
    /// prompt and every session of a worker of a release that wrote no such member, so a summary
    /// of one is byte for byte what that release reads. A session of such a worker shows no
    /// application. A closed session shows none: the application is what holds the foreground of
    /// a session, and a closed session has no foreground.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<String>,
}

/// What a session's root process is, where it is not an interactive shell.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionRoot {
    /// A command line the host started in a shell run non-interactively. The session closes when
    /// the command ends, and its closure record carries the command's own exit status.
    Command,
}

/// Where each of the three things a shell reads first came from, as the worker built its
/// environment.
///
/// Closed words and nothing a person typed: no value, no name and no path is in one, so a report
/// of it can be shown, exported and kept as it is. They describe what the session was started
/// with; a startup file changes the shell's own environment afterwards, as it does for any shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionEnvironmentSources {
    /// Where the shell's `PATH` came from.
    pub path: EnvironmentSource,
    /// Where the setting that decides the shell's character set came from: the first of
    /// `LC_ALL`, `LC_CTYPE` and `LANG` that is not empty, as a POSIX shell chooses it.
    ///
    /// The other categories are not summarised, and a session on Windows reads these variables
    /// only where a program there does; this is not the culture a PowerShell session has.
    pub locale: EnvironmentSource,
    /// Where the directory the shell was asked to start in came from. A directory the request
    /// names that is not one cannot be used as it is: the launch library starts the shell
    /// elsewhere or the launch fails, depending on the platform, and this still says the request
    /// named it.
    pub cwd: WorkingDirectorySource,
}

/// Where one variable of a session's environment came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentSource {
    /// The environment of the command line that created the session, filtered.
    CreatorSnapshot,
    /// The host's own environment, as the execution context it runs in has it.
    HostContext,
    /// A variable its owner has written into this host's configuration.
    ConfiguredAddition,
    /// A value the selected execution context supplied in place of the creator's.
    ExecutionContext,
    /// Nothing supplied it: the shell started without the variable.
    Unset,
}

impl EnvironmentSource {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreatorSnapshot => "creator_snapshot",
            Self::HostContext => "host_context",
            Self::ConfiguredAddition => "configured_addition",
            Self::ExecutionContext => "execution_context",
            Self::Unset => "unset",
        }
    }
}

/// Where the directory a session's shell started in came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkingDirectorySource {
    /// The create request named it.
    CreateRequest,
    /// The request named no directory. Linux and macOS default to the user's home if the worker can
    /// enter it and no start directory is fixed. Otherwise, including on Windows, the default is the
    /// root.
    WorkerDefault,
}

impl WorkingDirectorySource {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreateRequest => "create_request",
            Self::WorkerDefault => "worker_default",
        }
    }
}

/// A palette a session can be started with, chosen before the shell has produced anything.
///
/// Section 8 fixes the palette at creation and records where it came from. A preset is what a
/// no-probe or invisible creation selects, because neither has a terminal whose colours could be
/// asked for; the probe form carries the foreground and background a client learned from its own
/// bounded probe of the terminal the person is sitting at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PaletteRequest {
    /// One of the two presets.
    Preset(PalettePreset),
    /// The colours a client shared from its bounded probe.
    Probe(ProbedPalette),
}

impl PaletteRequest {
    /// Whether this form needs a terminal to have been asked.
    ///
    /// An invisible creation has no terminal, so colours attributed to a probe of one would be an
    /// invented provenance rather than a shared measurement.
    #[must_use]
    pub const fn needs_a_terminal(self) -> bool {
        matches!(self, Self::Probe(_))
    }
}

/// One of the two palettes a creation can select without asking a terminal anything.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PalettePreset {
    /// Dark text on a light background.
    Light,
    /// Light text on a dark background.
    Dark,
}

impl PalettePreset {
    /// Both presets, in declaration order.
    pub const ALL: [Self; 2] = [Self::Light, Self::Dark];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

impl fmt::Display for PalettePreset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The default foreground and background a client's bounded probe established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbedPalette {
    /// The default foreground the terminal reported.
    pub foreground: crate::projection::Rgb,
    /// The default background the terminal reported.
    pub background: crate::projection::Rgb,
}

/// Parameters of `session.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCreateParams {
    /// The environment to create in.
    pub environment_id: EnvironmentId,
    /// How the session is presented locally.
    pub presentation: Presentation,
    /// The shell to launch. Null selects the environment's configured default.
    pub shell: Nullable<String>,
    /// The shell integration mode.
    pub shell_mode: ShellMode,
    /// The working directory. Null selects the caller's directory from the snapshot.
    pub cwd: Nullable<String>,
    /// The starting geometry. Null uses the invisible default of 120x40.
    pub dimensions: Nullable<Dimensions>,
    /// How long the worker's execution context should last.
    pub worker_profile: WorkerProfile,
    /// The creator's environment snapshot. The host filters terminal identity and reserved
    /// KalaReach variables out of it, and execution-context values take precedence over it.
    pub environment_snapshot: Vec<EnvironmentVariable>,
    /// The palette this session starts with. Null takes the profile default.
    ///
    /// This is the one moment the palette can be chosen: section 8 fixes it at creation, and
    /// afterwards only an authorised explicit change moves it. The provenance is recorded either
    /// way, so a palette query can say where the session's colours came from.
    pub palette: Nullable<PaletteRequest>,
    /// How this session starts its root shell and what may be launched inside it.
    pub launch_profile: LaunchProfile,
    /// The terminal application a `terminal` presentation opens in, by its stable identifier.
    ///
    /// The first step of section 7's order. Null leaves the choice to the host, which detects what
    /// is installed; a named application this host does not have is `TERMINAL_UNAVAILABLE` rather
    /// than a substitution, because somebody asked for that terminal.
    pub terminal: Nullable<String>,
}

impl SessionCreateParams {
    /// Why this request's palette does not suit the presentation it asks for, when it does not.
    ///
    /// An invisible session has no terminal, so colours attributed to a bounded probe of one would
    /// record a provenance nothing measured. Such a creation selects a preset instead.
    #[must_use]
    pub fn palette_refusal(&self) -> Option<String> {
        let request = self.palette.as_ref()?;
        (self.presentation == Presentation::Invisible && request.needs_a_terminal()).then(|| {
            "an invisible session has no terminal to probe, so its palette is a light or dark \
             preset rather than probed colours"
                .to_owned()
        })
    }
}

/// The result of `session.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCreateResult {
    /// The created session.
    pub session: SessionSummary,
    /// The endpoint the creator can attach to without another controller call. Null when the
    /// session has already closed, which a repeated create token can return.
    pub endpoint: Nullable<String>,
    /// True when this result was replayed for a repeated create token rather than created now.
    pub deduplicated: bool,
    /// The presentation failure, when the session was created and its terminal could not be
    /// opened. The session above is real and usable; a failed presentation never retries
    /// execution and never creates a second session.
    pub presentation_error: Nullable<crate::error::ProtocolError>,
}

/// Parameters of `session.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionListParams {
    /// Restrict to one environment. Null lists every environment the caller may see.
    pub environment_id: Nullable<EnvironmentId>,
    /// Include sessions that have already closed.
    pub include_closed: bool,
}

/// The result of `session.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionListResult {
    /// The sessions, in display-number order.
    pub sessions: Vec<SessionSummary>,
}

/// Parameters of `session.open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionOpenParams {
    /// The session this connection is opened for. Null opens the connection for the host: it then
    /// serves the host's own reads and no session's worker.
    pub session_id: Nullable<SessionId>,
    /// The share the connection acts under for the session. Null is the device's pairing grant,
    /// and a share is never chosen on a device's behalf. A grant is named only with a session.
    pub grant_id: Nullable<GrantId>,
}

/// Which of a device's grants a connection acts under.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OpenedVia {
    /// The grant the device's pairing recorded.
    Pairing,
    /// A share issued to the device and redeemed by it.
    Share,
}

/// Why a share the device holds is no longer in force.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ShareEnd {
    /// Someone with the authority to withdraw it did.
    Revoked,
    /// Its time ran out, and the host has the end on record.
    Expired,
}

/// The result of `session.open`.
///
/// A share that has ended is an answer and not an error, because the device is entitled to know
/// that the share it asked to act under is over. The host says so only on proof: a refusal of any
/// other kind, a share the device never redeemed, a right the host's configuration removed and a
/// clock the host does not trust are refusals with their own codes, and none of them is reported
/// as an end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionOpenResult {
    /// The connection now acts under the grant the host decided.
    InForce {
        /// The session, as `session.read` shows it. Null for the host scope.
        session: Box<Nullable<SessionSummary>>,
        /// The environment the connection serves.
        environment_id: EnvironmentId,
        /// The grant the connection acts under.
        grant_id: GrantId,
        /// Whether that is the pairing grant or a share.
        via: OpenedVia,
        /// The rights the host decided the request with: the grant intersected with the host's
        /// policy and configured ceiling, not the grant as it was issued.
        actions: CanonicalSet<ActionRight>,
        /// Whether the grant reaches the session's live screen.
        includes_live_screen: bool,
        /// The moment the grant's history reaches back to, when it reaches any.
        history_from_ms: Nullable<TimestampMs>,
        /// When the grant is scheduled to end: the earlier of its own expiry and the pairing's.
        /// It is not the time a revoked share ended.
        ends_at_ms: Nullable<TimestampMs>,
    },
    /// The share is over.
    Ended {
        /// Why.
        reason: ShareEnd,
    },
}

/// Parameters of `session.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionReadParams {
    /// The session to read.
    pub session_id: SessionId,
}

/// The result of `session.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionReadResult {
    /// The session.
    pub session: SessionSummary,
    /// The endpoint a local client can attach to, while the session is running.
    pub endpoint: Nullable<String>,
    /// How this session starts its root shell and what may be launched inside it.
    ///
    /// Null where the host does not say, which is not the same as a session without a profile: a
    /// session that has already closed, whose profile decides nothing any more, and a live session
    /// whose worker is from a build that did not report one.
    pub launch_profile: Nullable<LaunchProfile>,
    /// The most recent command block the session's private hooks reported.
    ///
    /// Section 25's typed event: the command, its exit status, how long it ran and where. Null
    /// where the host does not say, which is not the same as no command having run: no hook has
    /// reported one, which is every session without a managed root integration; the caller's grant
    /// does not reach it; or the worker is from a build that did not report blocks.
    pub last_command_block: Nullable<crate::root::RootCommandBlockParams>,
    /// How many `shell.launch` confirmations this session is still waiting on its reader for.
    ///
    /// Work this host has admitted and not finished: a launch is with the reader, and the caller
    /// is waiting for the reader's decision. Null and zero are different answers. Null is the host
    /// not saying: a session with no managed root editor, one that has closed, or one whose worker
    /// is from a build that did not report a count. Zero is a session that could have one and has
    /// none.
    pub outstanding_launches: Nullable<U64>,
    /// What this worker has counted of the host's own metrics: the faults its session's terminal
    /// parser met and the failures of the adapters it brokers.
    ///
    /// Absent from the wire when the worker has counted nothing, and from a worker of a release
    /// that wrote no such member, so a result of one is byte for byte what that release reads. The
    /// totals are cumulative for the life of the worker, which is the life of the session. The
    /// labels are words the worker spells and the daemon reads against its own lists, so a word
    /// added to those lists later changes nothing in this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<crate::metrics::WorkerMetrics>,
    /// Whether this answer was given while the session was held by a storage call.
    ///
    /// A worker whose session is held longer than it waits for it answers from what it keeps
    /// outside the session: the work and launch counts are what the worker last recorded, and the
    /// members that need the session are null. The daemon's sleep scan reads this member and no
    /// other reader does: it never lowers what it counted for a session on such an answer.
    ///
    /// Absent from the wire when false, and from a worker of a release that wrote no such member,
    /// so a result of one is byte for byte what that release reads and reads as one given with the
    /// session taken. The daemon's own answer to `session.read` never carries it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// Parameters of `session.close`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCloseParams {
    /// The session to close.
    pub session_id: SessionId,
}

/// The result of `session.close`.
///
/// The initiating request receives this acceptance before the worker's own process can end.
/// Duplicate requests return the existing state rather than a second closure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCloseResult {
    /// The session that is closing or has closed.
    pub session_id: SessionId,
    /// The state at the moment of the reply.
    pub state: SessionState,
    /// Whether the closure was recorded durably.
    pub durability: Durability,
    /// The final record, once closure has finished.
    pub closure: Nullable<ClosureRecord>,
    /// The session as its worker described it in this answer: `closing` once the close is
    /// admitted, or `closed`.
    ///
    /// When this answer's `closure` carries the record, the summary's own `closure` is null: the
    /// record travels once. A worker built before that sends it in both places.
    ///
    /// The daemon keeps it for a read that meets the worker on its way out. It is absent where
    /// there is no worker's description to give: in the answer of a worker built before this
    /// member, in a host's own answer from a recorded closure, and in an answer to a caller whose
    /// authority does not reach the session's description. It is absent from the wire when it is
    /// absent, so such an answer is byte for byte what a reader built before this member expects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionSummary>,
}

#[cfg(test)]
mod tests {
    /// KR-REQ-08.44: the two forms a creation can name, spelled the way section 8 describes them.
    #[test]
    fn a_palette_request_is_either_a_preset_or_the_colours_a_probe_found() {
        use super::{PalettePreset, PaletteRequest, ProbedPalette};

        let preset = serde_json::to_value(PaletteRequest::Preset(PalettePreset::Light))
            .expect("a preset encodes");
        assert_eq!(preset, serde_json::json!({ "preset": "light" }));
        let probe = serde_json::to_value(PaletteRequest::Probe(ProbedPalette {
            foreground: crate::projection::Rgb {
                red: 0xd0,
                green: 0xd4,
                blue: 0xd8,
            },
            background: crate::projection::Rgb {
                red: 0x10,
                green: 0x12,
                blue: 0x18,
            },
        }))
        .expect("probed colours encode");
        assert_eq!(
            probe,
            serde_json::json!({
                "probe": {
                    "foreground": { "red": 208, "green": 212, "blue": 216 },
                    "background": { "red": 16, "green": 18, "blue": 24 },
                }
            })
        );
        assert!(
            PaletteRequest::Probe(ProbedPalette {
                foreground: crate::projection::Rgb {
                    red: 0,
                    green: 0,
                    blue: 0
                },
                background: crate::projection::Rgb {
                    red: 0,
                    green: 0,
                    blue: 0
                },
            })
            .needs_a_terminal()
        );
        assert!(!PaletteRequest::Preset(PalettePreset::Dark).needs_a_terminal());
    }

    /// KR-REQ-08.44: an invisible creation selects a preset, because it has nothing to probe.
    #[test]
    fn only_an_invisible_creation_refuses_a_probed_palette() {
        use super::{
            EnvironmentVariable, Nullable, PalettePreset, PaletteRequest, Presentation,
            ProbedPalette, SessionCreateParams, ShellMode,
        };

        let request = |presentation, palette| SessionCreateParams {
            environment_id: crate::ids::EnvironmentId::new(crate::scalars::Uuid::from_bytes(
                [7; 16],
            )),
            presentation,
            shell: Nullable::null(),
            shell_mode: ShellMode::NativeCompat,
            cwd: Nullable::null(),
            dimensions: Nullable::null(),
            worker_profile: crate::identity::WorkerProfile::HeadlessUser,
            environment_snapshot: Vec::<EnvironmentVariable>::new(),
            palette,
            launch_profile: LaunchProfile::default(),
            terminal: Nullable::null(),
        };
        let probed = Nullable::some(PaletteRequest::Probe(ProbedPalette {
            foreground: crate::projection::Rgb {
                red: 1,
                green: 2,
                blue: 3,
            },
            background: crate::projection::Rgb {
                red: 4,
                green: 5,
                blue: 6,
            },
        }));
        assert!(
            request(Presentation::Invisible, probed)
                .palette_refusal()
                .is_some()
        );
        assert!(
            request(Presentation::Attach, probed)
                .palette_refusal()
                .is_none()
        );
        assert!(
            request(Presentation::Terminal, probed)
                .palette_refusal()
                .is_none()
        );
        assert!(
            request(
                Presentation::Invisible,
                Nullable::some(PaletteRequest::Preset(PalettePreset::Light))
            )
            .palette_refusal()
            .is_none()
        );
        assert!(
            request(Presentation::Invisible, Nullable::null())
                .palette_refusal()
                .is_none()
        );
    }

    /// KR-REQ-08.71: a request can break more than one constraint, and all of them are reportable.
    #[test]
    fn every_violated_constraint_is_reportable_and_the_error_carries_the_first() {
        use super::{DimensionsError, MAX_CELLS, MAX_COLUMNS, MAX_ROWS};

        assert!(Dimensions::new(80, 24).violations().is_empty());
        // Inside both independent maxima and outside the cell count, which is the case the "all
        // three at once" rule exists for.
        assert_eq!(
            Dimensions::new(MAX_COLUMNS, MAX_ROWS).violations(),
            vec![DimensionsError::Cells {
                requested: 2_097_152,
                limit: MAX_CELLS
            }]
        );
        // Two at once: too many columns and, with them, too many cells.
        assert_eq!(
            Dimensions::new(MAX_COLUMNS + 1, 1_000).violations(),
            vec![
                DimensionsError::Columns {
                    requested: MAX_COLUMNS + 1,
                    limit: MAX_COLUMNS
                },
                DimensionsError::Cells {
                    requested: 2_049_000,
                    limit: MAX_CELLS
                }
            ]
        );
        // Three at once, with a product that would wrap if it were not checked.
        assert_eq!(
            Dimensions::new(u64::MAX, u64::MAX).violations(),
            vec![
                DimensionsError::Columns {
                    requested: u64::MAX,
                    limit: MAX_COLUMNS
                },
                DimensionsError::Rows {
                    requested: u64::MAX,
                    limit: MAX_ROWS
                },
                DimensionsError::Cells {
                    requested: u64::MAX,
                    limit: MAX_CELLS
                }
            ]
        );
        // A zero dimension is the zero it is, and breaks no cell bound.
        assert_eq!(
            Dimensions::new(0, 24).violations(),
            vec![DimensionsError::Columns {
                requested: 0,
                limit: MAX_COLUMNS
            }]
        );
        // And the error carries the first of them, which is what a refusal names.
        assert_eq!(
            Dimensions::new(u64::MAX, u64::MAX).validate(),
            Err(DimensionsError::Columns {
                requested: u64::MAX,
                limit: MAX_COLUMNS
            })
        );
    }

    use super::*;

    #[test]
    fn the_lifecycle_runs_forward_only() {
        assert!(SessionState::Creating.can_transition_to(SessionState::Live));
        assert!(SessionState::Live.can_transition_to(SessionState::Closing));
        assert!(SessionState::Closing.can_transition_to(SessionState::Closed));
        assert!(!SessionState::Closed.can_transition_to(SessionState::Live));
        assert!(!SessionState::Live.can_transition_to(SessionState::Creating));
        assert!(!SessionState::Live.can_transition_to(SessionState::Closed));
    }

    #[test]
    fn all_three_dimension_constraints_apply_at_once() {
        assert!(Dimensions::new(120, 40).validate().is_ok());
        assert!(Dimensions::new(2_048, 1_024).validate().is_err());
        assert_eq!(
            Dimensions::new(0, 40).validate(),
            Err(DimensionsError::Columns {
                requested: 0,
                limit: MAX_COLUMNS
            })
        );
        assert_eq!(
            Dimensions::new(2_049, 40).validate(),
            Err(DimensionsError::Columns {
                requested: 2_049,
                limit: MAX_COLUMNS
            })
        );
        assert_eq!(
            Dimensions::new(120, 1_025).validate(),
            Err(DimensionsError::Rows {
                requested: 1_025,
                limit: MAX_ROWS
            })
        );
        // Both maxima are individually valid and the product is not.
        assert_eq!(
            Dimensions::new(2_048, 1_024).validate(),
            Err(DimensionsError::Cells {
                requested: 2_097_152,
                limit: MAX_CELLS
            })
        );
    }

    #[test]
    fn the_cell_count_cannot_overflow() {
        assert_eq!(
            Dimensions::new(u64::MAX, u64::MAX).validate(),
            Err(DimensionsError::Columns {
                requested: u64::MAX,
                limit: MAX_COLUMNS
            })
        );
    }

    #[test]
    fn native_compat_does_not_claim_the_managed_editor() {
        assert!(!ShellMode::NativeCompat.claims_managed_editor());
        assert!(ShellMode::Managed.claims_managed_editor());
    }

    /// A close answer carries its worker's own description of the session, and one without it
    /// reads as carrying none: the answer of a worker built before the description, of a host
    /// answering from a recorded closure, or of a caller that may not read the session. None writes
    /// no key, so such an answer is byte for byte the shape a reader built before the description
    /// expects, and a key the schema does not declare is still refused.
    #[test]
    fn a_close_answer_carries_its_workers_description_or_reads_as_carrying_none() {
        use kr_cbor::{CanonicalMap, CanonicalValue};

        use crate::envelope::ParamsValue;

        let session_id = SessionId::new(crate::scalars::Uuid::from_bytes([9; 16]));
        let described = closing(session_id);
        let answer = |extra: Option<(&str, CanonicalValue)>| {
            let mut entries = vec![
                ("session_id".to_owned(), encoded(&session_id)),
                ("state".to_owned(), encoded(&SessionState::Closing)),
                ("durability".to_owned(), encoded(&Durability::Durable)),
                ("closure".to_owned(), CanonicalValue::Null),
            ];
            entries.extend(extra.map(|(name, value)| (name.to_owned(), value)));
            ParamsValue::new(CanonicalValue::Map(
                CanonicalMap::from_entries(entries).expect("an answer's members"),
            ))
        };

        let with = answer(Some(("session", encoded(&described))));
        let read: SessionCloseResult = with
            .to_typed()
            .expect("an answer with its worker's description reads");
        assert_eq!(
            ParamsValue::from_typed(&read).expect("encodes"),
            with,
            "and writes back as it came"
        );

        let without = answer(None);
        let read: SessionCloseResult = without
            .to_typed()
            .expect("an answer without a description reads");
        assert_eq!(
            ParamsValue::from_typed(&read).expect("encodes"),
            without,
            "an answer that carries none writes no key"
        );

        assert!(
            answer(Some(("described", encoded(&described))))
                .to_typed::<SessionCloseResult>()
                .is_err(),
            "a key the schema does not declare is refused"
        );
    }

    /// KR-REQ-07.25: a summary a worker wrote before the environment's sources were a member of
    /// it is read as it is written, and says the sources were not said; one that carries them
    /// writes the member and reads back.
    #[test]
    fn a_summary_written_before_the_environment_sources_are_a_member_is_still_read() {
        // The summary `closing` builds for the session of sixteen bytes of nine, as the release
        // before this member wrote it.
        const EARLIER: &str = concat!(
            "b063637764652f776f726b65737461746567636c6f73696e6767636c6f73757265f6676465736b746f70a2706c6f6769",
            "6e5f67656e65726174696f6ef6726465736b746f705f73657373696f6e5f6964f66a64696d656e73696f6e73a264726f",
            "7773181867636f6c756d6e7318506a73657373696f6e5f696450090909090909090909090909090909096a7368656c6c",
            "5f6d6f64656d6e61746976655f636f6d7061746a7368656c6c5f70617468672f62696e2f73686c726f6f745f70726f63",
            "657373f66d637265617465645f61745f6d73016d73657373696f6e5f65706f6368016e646973706c61795f6e756d6265",
            "72016e656e7669726f6e6d656e745f696450080808080808080808080808080808086e776f726b65725f70726f66696c",
            "656d686561646c6573735f75736572706174746163686d656e745f636f756e7400716170706c69636174696f6e5f7374",
            "617465f6",
        );
        let earlier = hex::decode(EARLIER).expect("hexadecimal");
        let session_id = SessionId::new(crate::scalars::Uuid::from_bytes([9; 16]));
        let read: SessionSummary =
            kr_cbor::from_canonical_slice(&earlier, &kr_cbor::Limits::DEFAULT)
                .expect("a summary an earlier release wrote is read");
        assert_eq!(read, closing(session_id));
        assert_eq!(read.environment_sources, None);

        let said = SessionSummary {
            environment_sources: Some(SessionEnvironmentSources {
                path: EnvironmentSource::ConfiguredAddition,
                locale: EnvironmentSource::Unset,
                cwd: WorkingDirectorySource::WorkerDefault,
            }),
            ..read
        };
        let written = kr_cbor::to_canonical_vec(&said).expect("encodes");
        let again: SessionSummary =
            kr_cbor::from_canonical_slice(&written, &kr_cbor::Limits::DEFAULT)
                .expect("a summary that carries its sources is read");
        assert_eq!(again, said);
    }

    /// `session_id` as its worker describes it once a close has been admitted.
    fn closing(session_id: SessionId) -> SessionSummary {
        SessionSummary {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: EnvironmentId::new(crate::scalars::Uuid::from_bytes([8; 16])),
            display_number: DisplayNumber::new(1),
            state: SessionState::Closing,
            shell_mode: ShellMode::NativeCompat,
            shell_path: "/bin/sh".to_owned(),
            cwd: "/work".to_owned(),
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1),
            dimensions: Dimensions::new(80, 24),
            attachment_count: U64::ZERO,
            application_state: Nullable::null(),
            root_process: Nullable::null(),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        }
    }

    /// `value` as KR-CBOR-1 writes it.
    fn encoded(value: &impl Serialize) -> kr_cbor::CanonicalValue {
        kr_cbor::to_canonical_value(value).expect("encodes")
    }
}
