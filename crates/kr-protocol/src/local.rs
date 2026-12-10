//! The local IPC handshake.
//!
//! Local sockets and named pipes carry the same typed frames as the network transport: one
//! [`crate::envelope::ControlFrame`] union serves both. What differs is authentication. There is no
//! paired device and no endpoint proof, so the host authenticates the operating-system caller
//! through peer credentials and then issues the action window itself. A local caller never
//! pretends to be a paired network device and never supplies its own window.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::actor::ActorIngress;
use crate::envelope::{MutationRequest, Request};
use crate::hello::{ActionWindow, PACKAGE_VERSION, PackageVersion, ProtocolVersion, ReceiveLimits};
use crate::identity::BootIdentity;
use crate::ids::{
    AttachmentId, AuthorityRevision, BuildId, CapabilityId, ConnectionId, ControllerGeneration,
    EnvironmentId, InputLeaseEpoch, RemoteDispatchLeaseId,
};
use crate::method::Method;
use crate::scalars::{CanonicalSet, Nullable, U64};

/// Which host process a local endpoint belongs to.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LocalRole {
    /// The per-environment control daemon.
    Controller,
    /// One session worker's private endpoint.
    Worker,
    /// The controller's owner-only rendezvous socket, which accepts only a worker's startup
    /// handshake.
    Rendezvous,
}

impl LocalRole {
    /// Every role, in declaration order.
    pub const ALL: &'static [Self] = &[Self::Controller, Self::Worker, Self::Rendezvous];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Controller => "controller",
            Self::Worker => "worker",
            Self::Rendezvous => "rendezvous",
        }
    }
}

/// What kind of client opened a local connection.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LocalClientKind {
    /// The `kr` command-line client.
    Cli,
    /// The control daemon connecting to a worker.
    Controller,
    /// A worker connecting to the control daemon.
    Worker,
    /// The companion app's own host connection.
    ///
    /// It says whose environment a session the client creates is started with: an app has no
    /// shell of its own to take one from, so the host gives such a session the environment of its
    /// own execution context. It confers nothing else, as no kind does.
    App,
}

/// The authenticated operating-system caller.
///
/// The host stamps this from the socket's peer credentials. It proves an OS identity, not human
/// intent: rights-enlarging owner operations still require the owner-confirmation contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalPeer {
    /// The caller's user identifier.
    pub uid: U64,
    /// The caller's primary group identifier.
    pub gid: U64,
    /// The caller's process identifier, where the platform reports one. A hint for diagnostics,
    /// never authority on its own.
    pub pid: Nullable<U64>,
}

/// Where a request that crossed a process bridge first entered, as the invoker declares it.
///
/// Section 3 has a request record the ingress it *originally* arrived on, `local_peer` or
/// `network_device`, and not merely the local IPC hop the bridge's helper makes at the destination.
/// A process bridge carries locally authenticated command-line invocations only, so the one
/// ingress a destination admits here is [`ActorIngress::LocalIpc`] (`local_peer`); a declaration of
/// any other is refused at the hello.
///
/// This is a record and a restriction, never authority. The destination authenticates the helper by
/// its own operating-system credentials and issues its own action window and generation, and
/// nothing in a declared origin widens what that connection may do. What it does is let the
/// destination know that the connection arrived over a bridge, so that a rule only a destination
/// can keep, such as a request crossing at most one bridge, is kept there and not left to the
/// helper alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeOrigin {
    /// The environment the invoker ran in.
    pub environment_id: EnvironmentId,
    /// The ingress the request originally arrived on.
    pub ingress: ActorIngress,
    /// Whether the terminal the invoker attaches from takes the clipboard writes the session it
    /// attaches to asks for.
    ///
    /// A restriction only. A worker that is told no sends no clipboard write to this connection's
    /// attachments and records what it would have sent, and one that is told yes sends what it
    /// sends every attachment that holds the input lease: the one writer a write is owed to. An
    /// invoker that declared yes where it should have said no could only be sent what a local
    /// attachment is sent.
    pub clipboard_writes: bool,
}

impl BridgeOrigin {
    /// Whether a destination admits a connection that declares this origin.
    #[must_use]
    pub const fn is_admissible(&self) -> bool {
        self.ingress.may_cross_process_bridge()
    }
}

/// The first frame a local client sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalHello {
    /// Every protocol version the client offers.
    pub offered_versions: Vec<ProtocolVersion>,
    /// The client build.
    pub build_id: BuildId,
    /// What kind of client this is. It says how to frame the conversation; it confers nothing.
    pub client: LocalClientKind,
    /// The capabilities the client offers.
    pub capabilities: CanonicalSet<CapabilityId>,
    /// The client's own receive limits.
    pub max_receive: ReceiveLimits,
    /// Where this connection's requests originally entered, when it is a process bridge's helper
    /// connecting on an invoker's behalf.
    ///
    /// Absent for every other client, and then omitted from the frame, so a hello that declares no
    /// origin is the frame it always was and a process that outlived an upgrade still reads it. A
    /// host or worker of a build before this member refuses a hello that carries one, which fails
    /// closed. Absence is not a shape to be read two ways: it means the connection is not bridged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<BridgeOrigin>,
}

/// The first frame the host sends back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalHelloAck {
    /// The version both sides will use.
    pub selected_version: ProtocolVersion,
    /// Which host process answered.
    pub role: LocalRole,
    /// The connection identity the host assigned.
    pub connection_id: ConnectionId,
    /// The environment this endpoint belongs to.
    pub environment_id: EnvironmentId,
    /// The boot the host is running.
    pub boot_identity: BootIdentity,
    /// The caller the host authenticated.
    pub peer: LocalPeer,
    /// The first action window of this connection.
    ///
    /// It carries a validity *duration*, not a deadline: the authoritative deadline lives on the
    /// host's suspend-aware continuous clock, and the host renews the window on this connection
    /// without being asked. A client schedules its own expectations from the duration and never
    /// computes an expiry the host will honour.
    pub action_window: ActionWindow,
    /// The capabilities both sides will use.
    pub capabilities: CanonicalSet<CapabilityId>,
    /// The limits both sides will use.
    pub max_receive: ReceiveLimits,
    /// The build of the process that answered: its build identifier, and the version of the
    /// protocol package it was built from.
    ///
    /// A client that attaches a terminal refuses a worker on this before it asks the worker for
    /// anything, when the two versions do not share a compatibility level
    /// ([`PackageVersion::shares_frames_with`]), rather than meet a frame it cannot read. A
    /// process of a build before this member states none. Its answer is still read, by a daemon
    /// that goes on speaking to the workers that outlived its upgrade and by every client, and a
    /// client that attaches takes it for an earlier build.
    ///
    /// Remove the default and the omission once no process of a build before this member can
    /// still be running, which is when every session that was live across the upgrade has closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<LocalBuild>,
}

/// The build of a local host process, as it states it in its answer to a hello.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalBuild {
    /// The process's build identifier: its program name and its release.
    pub build_id: BuildId,
    /// The version of the protocol package the process was built from.
    pub protocol_version: PackageVersion,
}

impl LocalBuild {
    /// The release a worker states it runs: its build identifier `kr-worker/<release>`.
    ///
    /// None for a build that is not a worker's and for one that states no release.
    #[must_use]
    pub fn worker_release(&self) -> Option<crate::update::ReleaseName> {
        let release = self.build_id.as_str().strip_prefix("kr-worker/")?;
        crate::update::ReleaseName::new(release).ok()
    }

    /// This build, as the process whose build identifier is `build_id` states it.
    #[must_use]
    pub fn this(build_id: BuildId) -> Self {
        Self {
            build_id,
            protocol_version: PACKAGE_VERSION,
        }
    }
}

/// The capability a worker states when it reads the history scope a forwarded read carries
/// ([`ForwardedRequest::history`]).
///
/// A control daemon of level 0.74 or earlier read it before it sent a scope. Every worker of a
/// retained level states it, and so does this release's. The version is the second: a scope names
/// approvals by the broker's resource identity.
pub const FORWARDED_HISTORY_SCOPE: &str = "forwarded.history-scope/2";

/// The capability a worker states when it holds a local caller to what the control daemon tells it
/// the host's local owner may do ([`crate::worker::LocalAccess`]).
///
/// A control daemon of level 0.74 or earlier sent the statement only to a worker that states
/// this.
pub const LOCAL_ACCESS: &str = "local.access/1";

/// The capability a worker states when it holds a forwarded `question.read` to the history scope
/// the read carries.
///
/// A control daemon of level 0.74 or earlier sent a question read that carries a scope only to a
/// worker that states this.
pub const FORWARDED_QUESTION_SCOPE: &str = "forwarded.question-scope/1";

/// The capability a worker states when it reads, on a forwarded frame, whether the caller may be
/// shown a quiet item ([`ForwardedRequest::items_readable`] and
/// [`ForwardedMutation::items_readable`]).
///
/// A control daemon sends the member only to a worker that states this, and never when it is
/// false: a worker built before the item kind denies an unknown member of a frame, and a worker
/// that states this reads an absent member as false, so an item is never shown on a frame that does
/// not say so.
pub const FORWARDED_ITEM_REACH: &str = "forwarded.item-reach/1";

/// The capability a worker states when it serves a file offer: it makes a file item from
/// `item.create`, reads the file form's reach on a forwarded frame
/// ([`ForwardedRequest::file_items_readable`] and [`ForwardedMutation::file_items_readable`]), and
/// answers the daemon's three offer calls on a connection of role
/// [`ControllerConnectionRole::Offer`].
///
/// A control daemon sends the member, declares the role and sends the calls only to a worker that
/// states this, and never sends the member when it is false. A worker built before files were
/// offered denies an unknown member of a frame, reads no file item and does not know the role. A
/// worker of this build knows each of them and binds the role, but until it states this it refuses
/// a file item in the words of a host that cannot offer files and refuses each call as one it does
/// not serve.
pub const FORWARDED_OFFER: &str = "forwarded.offer/1";

/// What a worker answers a method it does not list, whoever asks.
pub const METHOD_NOT_REACHABLE: &str = "the method is not reachable from a local caller";

/// The capability a worker states when it holds what it retains to the history scope a forwarded
/// frame carries: the first answer to a `question.answer` or `question.cancel`, the answer to a
/// duplicate of any mutation, and the answer to an `action.read`.
///
/// A control daemon of level 0.74 or earlier sent a mutation's scope
/// ([`ForwardedMutation::history`]) only to a worker that states this.
pub const FORWARDED_RESULT_SCOPE: &str = "forwarded.result-scope/1";

/// The capability a worker states when it reads the grant a forwarded `session.attach` was decided
/// under ([`ForwardedMutation::screen_basis`]) and draws the attachment the screen that grant
/// allows.
///
/// A control daemon of level 0.74 or earlier refused a share's attach to a worker that does not
/// state this.
pub const FORWARDED_SCREEN_BASIS: &str = "forwarded.screen-basis/1";

/// The capability a worker states when it reads which grants and devices an authority revision
/// withdrew ([`crate::worker::AuthorityRevisionNotice::reach`]) and fences the input of those
/// callers alone.
///
/// A control daemon of level 0.74 or earlier named a revision's reach only to a worker that states
/// this.
pub const AUTHORITY_REVISION_REACH: &str = "authority.revision-reach/1";

/// The capability a worker states when it serves `agent.instances`.
///
/// A control daemon of level 0.74 or earlier sent the read only to a worker that states this.
pub const AGENT_INSTANCES_READ: &str = "agent.instances/1";

/// The capability a worker states when it serves `shell.launch.surface`.
///
/// A client on the same machine asks the read only of a worker that states this, as a daemon of an
/// earlier release did: a worker of an earlier release has no row for the method and would refuse
/// it as it refuses a method it does not serve, which reads as a missing right. This release's
/// daemon forwards the read to every worker, because every worker of a level it retains states it.
pub const SHELL_LAUNCH_SURFACE_READ: &str = "shell.launch.surface/1";

/// The capability a worker states when it serves `session.command.result`.
///
/// A client on the same machine asks the read only of a worker that states this: a worker of an
/// earlier release has no row for the method and would refuse it as it refuses a method it does not
/// serve, which reads as a missing right. The control daemon forwards the read to no worker.
pub const SESSION_COMMAND_RESULT_READ: &str = "session.command.result/1";

/// The capability a worker states when it serves the input lane: the window and its credit, the
/// position checks of a release, a detach and a launch, the count of what an end discarded, and
/// the launch marker.
///
/// A control daemon and a client send a lane request, a position or a count member only to a
/// worker that states this, because a worker of an earlier release refuses what it does not know.
pub const INPUT_LANE: &str = "input.lane/1";

/// The worker accepts a recorded grant cap without treating an unreadable index as clearance.
pub const UNKNOWN_REVOCATION: &str = "plugin.unknown-revocation/1";

/// The kind of grant a forwarded `session.attach` was decided under, which decides how much of the
/// session's screen the attachment is drawn.
///
/// The worker holds no grants, so the daemon says. An attach that says nothing is drawn the least:
/// the daemon that wrote it did not say it was decided under a pairing grant, and a share is the
/// grant whose issuer was shown the screen as text and nothing behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScreenBasis {
    /// The device's pairing grant: no issuer was shown a preview of what it is sent, and its
    /// attachment is drawn the live screen, with the titles and the link targets the application
    /// set.
    Pairing,
    /// A share, whose issuer was shown the screen as text before it existed: its attachment is
    /// drawn that and no more, with no title and no link target.
    Share,
}

/// What a worker's statement of the clock floor it maps starts with. The rest is the floor's
/// identity, as 32 lowercase hexadecimal digits.
pub const UTC_FLOOR_PREFIX: &str = "utc-floor/";

/// The capability that states the clock floor a worker maps, by the floor's identity.
///
/// # Panics
///
/// Never: the statement is 42 characters, well inside what a capability identifier holds.
#[must_use]
pub fn utc_floor_capability(identity: &[u8; 16]) -> CapabilityId {
    let mut text = String::with_capacity(UTC_FLOOR_PREFIX.len() + 32);
    text.push_str(UTC_FLOOR_PREFIX);
    for byte in identity {
        text.push_str(&format!("{byte:02x}"));
    }
    CapabilityId::new(text).expect("a clock floor statement fits a capability identifier")
}

/// The identity of the clock floor a set of capabilities states, when it states exactly one.
///
/// A statement that is not 32 lowercase hexadecimal digits states nothing, and neither do two.
#[must_use]
pub fn stated_utc_floor(capabilities: &CanonicalSet<CapabilityId>) -> Option<[u8; 16]> {
    let mut stated = capabilities
        .iter()
        .filter_map(|capability| capability.as_str().strip_prefix(UTC_FLOOR_PREFIX));
    let digits = stated.next()?;
    if stated.next().is_some() || digits.len() != 32 {
        return None;
    }
    let mut identity = [0_u8; 16];
    for (index, pair) in digits.as_bytes().chunks_exact(2).enumerate() {
        let value = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        identity[index] = (value(pair[0])? << 4) | value(pair[1])?;
    }
    Some(identity)
}

/// Whether a set of rights may travel to a worker beside a [`ForwardedMutation`]: never with
/// `voice.use` in it.
///
/// A voice grant is decided only inside the control daemon. The device door decides a forwarded
/// method under the pairing grant with `voice.use` taken out, and the methods that need it are the
/// daemon's own voice methods. The one effect the voice module forwards, a close the device
/// confirmed, names the voice grant and carries the right to close and no voice right; withdrawing
/// that grant owes a fence while such a close can still run at a worker, and not otherwise. A
/// forwarded mutation whose rights this answers false for is neither encoded nor decoded, and both
/// builders of one refuse such a set before anything is sent.
#[must_use]
pub fn may_travel_to_a_worker(
    rights: &crate::scalars::CanonicalSet<crate::rights::ActionRight>,
) -> bool {
    !rights.contains(&crate::rights::ActionRight::VoiceUse)
}

/// The remote dispatch lease the control daemon holds for a worker, as it travels beside a mutation
/// it forwards for a paired device.
///
/// Remote dispatch needs a live authority lease from the current controller generation and
/// revision, valid for at most five seconds, and the worker is where the dispatch is. The daemon
/// takes the lease at the moment it forwards, so what arrives is a renewal made for this
/// dispatch; the worker holds it to what it has itself acknowledged and installed, and to its own
/// clock, in the serial path immediately before the dispatch marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForwardedLease {
    /// The lease's identity, as the daemon's issuer names it. The worker decides nothing by it.
    pub lease_id: RemoteDispatchLeaseId,
    /// The controller generation that issued it. A replacement controller advances this, and a
    /// lease of an earlier generation is no lease.
    pub controller_generation: ControllerGeneration,
    /// The authority revision the lease is bound to: the one the worker acknowledged.
    pub authority_revision: AuthorityRevision,
    /// When the lease ends, on the machine's own continuous clock, as
    /// [`ForwardedMutation::accepted_deadline_boot_ms`] is. A worker holds a lease to five seconds
    /// whatever this says.
    pub deadline_boot_ms: U64,
}

/// Whether a mutation forwarded for a paired device needs the remote dispatch lease.
///
/// Every method does but `session.close`: stopping owned execution does not depend on the lease, as
/// local terminal input and native local forwarding do not, and a device may always stop what it is
/// authorised to stop. The daemon forwards a close without one and the worker admits it without.
#[must_use]
pub const fn needs_a_dispatch_lease(method: Method) -> bool {
    !matches!(method, Method::SessionClose)
}

/// A mutation the host admitted for a caller, passed to the component that owns its subject.
///
/// The control daemon owns admission: it authenticates the caller, stamps the freshness window,
/// checks the envelope and derives the accepted deadline. The worker owns the subject. Forwarding
/// carries the caller's mutation to the worker **unchanged**, because the mutation is what the
/// payload digest covers and what the caller will retry with: rewriting any of it would give the
/// worker a different action from the one the caller asked for.
///
/// What travels beside it is what the worker cannot establish for itself: which principal the host
/// verified, the rights the grant it was checked against carries, and the deadline the host
/// accepted. The worker performs the action under all three.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForwardedMutation {
    /// The caller's mutation, exactly as it arrived at the host.
    pub mutation: MutationRequest,
    /// The actor the host verified, with the ingress it arrived on.
    pub actor: crate::actor::ActorEnvelope,
    /// The rights the grant named in the envelope carries, as the host resolved them.
    ///
    /// Section 8 makes an attachment's granted capabilities the requested ones intersected with
    /// the actor's rights, and the worker is where an attachment is admitted. It holds no grants,
    /// so the rights travel with the mutation that needs them rather than being asked for again.
    ///
    /// Empty when the envelope names no grant, which is what a locally authenticated caller's
    /// operating-system identity is. The worker narrows nothing for such a caller: there is no
    /// grant to narrow by, and its peer credentials already proved it is this user.
    #[serde(with = "worker_rights")]
    #[schemars(with = "CanonicalSet<crate::rights::ActionRight>")]
    pub grant_rights: CanonicalSet<crate::rights::ActionRight>,
    /// The deadline the host derived at first admission, on the machine's own continuous clock.
    ///
    /// Milliseconds since this boot, from the clock the operating system keeps for the whole
    /// machine: `CLOCK_BOOTTIME` on Linux and `CLOCK_MONOTONIC` on Apple. Two processes on one boot
    /// read the same clock, so this is the same instant on both sides of the socket and nothing has
    /// to guess at what the journey cost.
    ///
    /// Not a wall-clock time and not a process-anchored one. A wall-clock instant would be
    /// comparable and also steppable, which is the one property a deadline cannot have; a
    /// process-anchored instant is not comparable at all. A deadline from a previous boot reads as
    /// long past, because the clock restarts at the boot, so a stale one expires rather than being
    /// honoured.
    pub accepted_deadline_boot_ms: U64,
    /// The history scope of the grant the host decided this mutation under.
    ///
    /// Section 10 narrows a grant's history in one place, the shared host-side filter, and the
    /// worker applies it to the answer it gives the caller: the first answer to a question, and
    /// the retained answer to a duplicate. The worker holds no grants, so the scope travels with
    /// the mutation. It is absent for a caller acting under no grant. Absence never widens what a
    /// caller is shown: a worker shows retained content without a scope only to a caller it can
    /// see is the local owner.
    ///
    /// It is absent from the wire when it is absent, so a mutation without one is byte for byte
    /// what a worker built before scopes travelled with mutations reads, and the daemon's own link
    /// for a local caller's action never writes one. A daemon sends one to every worker, because
    /// every worker of a level this release retains states [`FORWARDED_RESULT_SCOPE`]; a daemon of
    /// level 0.74 or earlier sent one only to a worker that stated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::grant::HistoryScope>,
    /// The kind of grant the host decided this mutation under, for a `session.attach` only.
    ///
    /// An attachment decided under a share is drawn the screen the share's issuer was shown: the
    /// text and how it is drawn, and no window title, no title stack and no link target, which the
    /// preview did not show. One decided under a device's pairing grant is drawn the live screen.
    /// A frame that says nothing is drawn as a share's is, because the worker cannot tell which it
    /// is and the narrower reading discloses nothing the other does not.
    ///
    /// It is absent from the wire when it is absent, so a frame without one is byte for byte what a
    /// worker built before it read, and a daemon sends it to every worker, because every worker of
    /// a level this release retains states [`FORWARDED_SCREEN_BASIS`]; a daemon of level 0.74 or
    /// earlier sent it only to a worker that stated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_basis: Option<ScreenBasis>,
    /// The workflow run a `session.close` from a workflow acts for.
    ///
    /// A worker admits a close under the workflow ingress only for a session whose launch
    /// provenance names this run, and admits the field under no other method or ingress.
    ///
    /// It is absent from the wire when it is absent, so a mutation without one is byte for byte
    /// what a worker built before workflows closed their own sessions reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<crate::ids::WorkflowRunId>,
    /// The remote dispatch lease the daemon took for this mutation, for a paired device's.
    ///
    /// Absent for a local caller, whose actions do not depend on the lease, and for
    /// `session.close` ([`needs_a_dispatch_lease`]).
    ///
    /// It is absent from the wire when it is absent. A worker admits a paired device's mutation
    /// that needs a lease only with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<ForwardedLease>,
    /// Whether the caller may be shown a quiet item, and may dismiss one.
    ///
    /// True only for an owner device whose hello offered the capability of the item kind: the
    /// daemon decides it from the device's present record and its connection's selection. A worker
    /// answers every path that names or lists an item, for a caller that this does not name, as it
    /// answers an identifier it does not know.
    ///
    /// It is absent from the wire when it is false, and the daemon sends it only to a worker that
    /// states [`FORWARDED_ITEM_REACH`], so every other frame is byte for byte what a worker built
    /// before the item kind reads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub items_readable: bool,
    /// Whether the caller may be shown a file item: an owner device whose hello offered the
    /// capability of the file form, which a device that offered only the link form never does.
    ///
    /// It is absent from the wire when it is false, and the daemon sends it only to a worker that
    /// states [`FORWARDED_OFFER`], so every other frame is byte for byte what a worker built
    /// before the file form reads. A worker that states it reads an absent member as false, and
    /// shows no file item on a frame that does not say so.
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_items_readable: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// The rights beside a forwarded mutation, as they are encoded and decoded: a set that holds
/// `voice.use` is refused both ways ([`may_travel_to_a_worker`]), so no frame carries it, whoever
/// builds it and however it is sent.
mod worker_rights {
    use serde::{Deserialize as _, Serialize as _};

    use crate::rights::ActionRight;
    use crate::scalars::CanonicalSet;

    /// Why a set is refused.
    const REFUSED: &str = "voice.use never travels to a worker";

    pub fn serialize<S: serde::Serializer>(
        rights: &CanonicalSet<ActionRight>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if !super::may_travel_to_a_worker(rights) {
            return Err(serde::ser::Error::custom(REFUSED));
        }
        rights.serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<CanonicalSet<ActionRight>, D::Error> {
        let rights = CanonicalSet::<ActionRight>::deserialize(deserializer)?;
        if !super::may_travel_to_a_worker(&rights) {
            return Err(serde::de::Error::custom(REFUSED));
        }
        Ok(rights)
    }
}

/// What one of the control daemon's connections to a worker is for.
///
/// A daemon needs more than one connection to a worker, because a worker's attachments,
/// subscriptions and input lane belong to the connection that created them: a device's attachment
/// cannot share a connection with the daemon's own housekeeping. Only one of those connections
/// carries the environment's authority, and a connection says which it is *before* it presents a
/// generation token, so the worker never has to guess and a proxy never displaces the authority.
///
/// It confers nothing on its own. Every one of these connections still proves which generation it
/// speaks for, and only the holder of the environment's signing key can produce that proof.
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
pub enum ControllerConnectionRole {
    /// The connection that speaks for the environment's authority. It announces authority
    /// revisions, and presenting a generation on it fences whatever held that authority before.
    #[default]
    Authority,
    /// A connection the daemon opened on behalf of one caller it authenticated elsewhere.
    ///
    /// It forwards that caller's admitted reads and mutations and owns their attachment, and it
    /// announces nothing. A replacement generation fences it along with the authority itself.
    Proxy,
    /// The connection the daemon reads this session's attention sources over.
    ///
    /// It carries the attention source and text requests and nothing else. A newer one replaces
    /// it, and a replacement generation fences it along with the authority itself.
    Attention,
    /// The connection the daemon reads this session's description facts over.
    ///
    /// It carries the description facts request and nothing else, and holds one of them at a
    /// time. A newer one replaces it, and a replacement generation fences it along with the
    /// authority itself.
    Descriptions,
    /// The connection the daemon asks a worker to perform the disclosed desktop checks over.
    ///
    /// It carries the checks request and nothing else, and the worker performs one run at a time
    /// whatever connections ask. The run takes a screen image and starts an application, so it can
    /// last about two minutes; a connection of its own keeps the authority connection free for the
    /// work that has a deadline. A newer one replaces it, and a replacement generation fences it
    /// along with the authority itself.
    Checks,
    /// The connection the daemon carries one attachment's typing to the worker over.
    ///
    /// It is a second link for an attachment that a `Proxy` connection owns, and it borrows that
    /// connection's binding: it holds no attachment of its own, so closing it detaches nothing. It
    /// carries `input.write` for that attachment and nothing else, so a key never waits behind the
    /// requests of the proxy connection. The worker answers each write, and writes the lane's own
    /// frames ([`InputLaneReady`] and the events [`LaneWindow`], [`LaneCredit`] and
    /// [`LaneLaunch`]). A replacement generation fences it along with the authority itself. A
    /// worker serves the role only once it binds input lanes and refuses it until then. The daemon
    /// declares it only to a worker that states the input lane.
    ProxyInput,
    /// The connection the daemon asks a worker about the files offered in its session over.
    ///
    /// It carries the three offer calls ([`crate::offer::OfferSourceRequest`],
    /// [`crate::offer::OfferConfirmRequest`] and [`crate::offer::OfferCloseRequest`]) and nothing
    /// else. A connection of its own keeps the authority connection free: an exchange that is given
    /// up, as a call that outlasts its deadline is, closes the link it was made on, and a lost
    /// authority link stops the worker's lease and with it every mutation of a paired device. A
    /// time-out here closes this link alone. A newer one replaces it, and a replacement generation
    /// fences it along with the authority itself. The daemon declares it only to a worker that
    /// states [`FORWARDED_OFFER`].
    Offer,
}

impl ControllerConnectionRole {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Authority => "authority",
            Self::Proxy => "proxy",
            Self::Attention => "attention",
            Self::Descriptions => "descriptions",
            Self::Checks => "checks",
            Self::ProxyInput => "proxy_input",
            Self::Offer => "offer",
        }
    }
}

/// What the daemon says first on a connection whose role is [`ControllerConnectionRole::ProxyInput`],
/// after the role and the generation token: which attachment this lane carries typing for.
///
/// The worker binds the lane only when `proxy_connection` names a live `Proxy` connection of the
/// same generation that owns the attachment, and refuses it otherwise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputLane {
    /// The `Proxy` connection whose binding this lane borrows: the connection id the worker gave
    /// that link.
    pub proxy_connection: ConnectionId,
    /// The attachment the lane carries typing for.
    pub attachment_id: AttachmentId,
}

/// The worker's answer to [`InputLane`], and the first frame it writes on the lane.
///
/// The lane's own frames follow it in the order the worker's ledger changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputLaneReady {
    /// The lease epoch at the moment of the bind.
    pub epoch: InputLeaseEpoch,
    /// True when the lane's attachment holds the lease at `epoch`, so the lane has a window.
    pub holder: bool,
    /// The window's frames, as queue entries: `InputClaim::frames` counts two for each frame.
    /// Nought when the lane is not the holder's.
    pub frames: u32,
    /// The window's bytes, as `InputClaim::bytes` counts them. Nought when the lane is not the
    /// holder's.
    pub bytes: U64,
}

/// The lane's window for one lease epoch, an event the worker sends on a lane.
///
/// It is sent when an epoch starts for the lane's attachment, with `holder` true and the window,
/// and when the lane's attachment loses the lease, with `holder` false and `ended` set. The
/// `epoch` is the epoch that the event speaks of: after a release that leaves no holder it is the
/// epoch that ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneWindow {
    /// The epoch this event speaks of.
    pub epoch: InputLeaseEpoch,
    /// True when the lane's attachment holds the lease at `epoch`.
    pub holder: bool,
    /// The window's frames, as queue entries: `InputClaim::frames` counts two for each frame.
    /// Nought when `holder` is false.
    pub frames: u32,
    /// The window's bytes, as `InputClaim::bytes` counts them. Nought when `holder` is false.
    pub bytes: U64,
    /// Set when the lane's attachment lost the lease: which epoch ended and how much it discarded.
    pub ended: Nullable<LaneEnded>,
}

/// An epoch that ended for a lane's attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneEnded {
    /// The epoch that ended.
    pub epoch: InputLeaseEpoch,
    /// How many bytes the end discarded.
    pub fenced_bytes: U64,
}

/// Room given back to a lane's window, an event the worker sends on a lane when it has written
/// frames of the epoch to the terminal.
///
/// A host ignores it when `epoch` is not the epoch it is serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneCredit {
    /// The epoch the room belongs to.
    pub epoch: InputLeaseEpoch,
    /// Queue entries given back, as `InputClaim::frames` counts them: two for each frame.
    pub frames: u32,
    /// Bytes given back, as `InputClaim::bytes` counts them.
    pub bytes: U64,
}

/// The worker has dealt with a launch, an event the worker sends on the lane of the attachment
/// that asked for it.
///
/// It means that later typing is now ordered by the worker's own fence, or that nothing is left to
/// order. It says nothing about the launch's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneLaunch {
    /// The attachment that asked for the launch.
    pub attachment_id: AttachmentId,
    /// The client's number of the launch.
    pub launch: u32,
}

/// A read the host admitted for a caller, passed to the component that owns its subject.
///
/// A read needs forwarding for the same reason a mutation does, and for one reason more. The
/// subject is the worker's, and the daemon owns admission; but a read is also *attributed*: the
/// de-duplication key of a retained receipt is the verified actor and the action together, so a
/// read that asks about an action has to ask as the caller rather than as the proxy. A plain
/// request carries no actor, and serving one on the proxy's own principal would answer about the
/// proxy's actions instead of the caller's.
///
/// What travels beside the request is the actor the host verified, including the ingress it
/// arrived on. The worker checks the method against *that* ingress, so a method the registry keeps
/// to private IPC stays unreachable for a paired device even though the frame arrived on a socket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForwardedRequest {
    /// The caller's request, exactly as it arrived at the host.
    pub request: Request,
    /// The actor the host verified, with the ingress it arrived on.
    pub actor: crate::actor::ActorEnvelope,
    /// When the authority behind this request runs out, on the machine's own continuous clock.
    ///
    /// A read is not a mutation and carries no accepted deadline, but the authority behind it
    /// still ends: a grant expires while the request is in the worker's queue, and raw input is a
    /// request. The worker compares this inside the boundary that decides what reaches the
    /// application, so bytes admitted a moment before an expiry are not written after it. Null
    /// when the caller's authority is not something that expires, which is what a locally
    /// authenticated caller's operating-system identity is.
    pub authority_deadline_boot_ms: crate::scalars::Nullable<crate::scalars::U64>,
    /// The history scope of the grant the host decided this read under.
    ///
    /// Section 10 narrows a grant's history in one place, the shared host-side filter, and the
    /// worker applies that filter to what it retains: an agent's semantic history, an approval's
    /// record and the session's questions. The worker holds no grants, so the scope travels with
    /// the read. It is absent for a caller acting under no grant. Absence never widens what a
    /// caller reads: a worker serves retained history without a scope only to a caller it can see
    /// is the local owner, and refuses anybody else.
    ///
    /// It is absent from the wire when it is absent, so a read without one is byte for byte what a
    /// worker built before scopes travelled reads. A daemon sends one, and a question read with
    /// one, to every worker, because every worker of a level this release retains states
    /// [`FORWARDED_HISTORY_SCOPE`] and [`FORWARDED_QUESTION_SCOPE`]; a daemon of level 0.74 or
    /// earlier sent one only to a worker that stated the first, and a question read with one only
    /// to a worker that stated both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::grant::HistoryScope>,
    /// Whether the caller may be shown a quiet item, as [`ForwardedMutation::items_readable`] says
    /// of a mutation: a read that lists or names an item, or replays a retained result that holds
    /// one, shows it only when this is true.
    ///
    /// It is absent from the wire when it is false, and the daemon sends it only to a worker that
    /// states [`FORWARDED_ITEM_REACH`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub items_readable: bool,
    /// Whether the caller may be shown a file item, as
    /// [`ForwardedMutation::file_items_readable`] says of a mutation.
    ///
    /// It is absent from the wire when it is false, and the daemon sends it only to a worker that
    /// states [`FORWARDED_OFFER`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_items_readable: bool,
}

#[cfg(test)]
mod tests {
    use super::{BridgeOrigin, LocalClientKind, LocalHello};
    use crate::actor::ActorIngress;
    use crate::envelope::{ControlFrame, ParamsValue, Request};
    use crate::hello::{PROTOCOL_VERSION, ReceiveLimits};
    use crate::ids::{BuildId, EnvironmentId, RequestId};
    use crate::method::{Method, MethodVersion};
    use crate::scalars::CanonicalSet;

    /// Each connection role has a wire name of its own, which is what its string is, and the
    /// daemon's description link is one of them: the worker declares it before it presents a
    /// generation, as it declares the attention link.
    #[test]
    fn every_connection_role_has_its_own_wire_name_and_the_description_link_is_one() {
        use super::ControllerConnectionRole as Role;

        let roles = [
            Role::Authority,
            Role::Proxy,
            Role::Attention,
            Role::Descriptions,
            Role::Offer,
        ];
        let mut names: Vec<&str> = roles.iter().map(|role| role.as_str()).collect();
        for role in roles {
            assert_eq!(
                serde_json::to_value(role).expect("a role encodes"),
                role.as_str(),
                "the wire string is the name"
            );
            let declared = ControlFrame::ControllerRole(role);
            let encoded = serde_json::to_value(&declared).expect("a frame encodes");
            let decoded: ControlFrame = serde_json::from_value(encoded).expect("it decodes");
            assert_eq!(decoded, declared);
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), roles.len(), "no two roles share a name");
        assert_eq!(Role::Descriptions.as_str(), "descriptions");
        assert_eq!(Role::Offer.as_str(), "offer");
    }

    #[test]
    fn a_worker_states_the_clock_floor_it_maps_by_its_identity() {
        use crate::ids::CapabilityId;
        use crate::scalars::CanonicalSet;

        let identity = [0xa5_u8; 16];
        let stated = super::utc_floor_capability(&identity);
        assert_eq!(
            stated.as_str(),
            "utc-floor/a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5"
        );
        let capabilities: CanonicalSet<CapabilityId> = [stated.clone()].into_iter().collect();
        assert_eq!(super::stated_utc_floor(&capabilities), Some(identity));

        // A worker of an earlier build states nothing, and a statement this build cannot read
        // states no floor.
        assert_eq!(super::stated_utc_floor(&CanonicalSet::new()), None);
        let upper: CanonicalSet<CapabilityId> =
            [CapabilityId::new("utc-floor/A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5").expect("text")]
                .into_iter()
                .collect();
        assert_eq!(super::stated_utc_floor(&upper), None);
        let two: CanonicalSet<CapabilityId> = [stated, super::utc_floor_capability(&[1_u8; 16])]
            .into_iter()
            .collect();
        assert_eq!(super::stated_utc_floor(&two), None, "two floors state none");
    }

    /// A forwarded mutation that carries `voice.use` is neither encoded nor decoded, however it is
    /// built; one that does not round-trips.
    #[test]
    fn a_forwarded_mutation_never_carries_a_voice_right_in_either_direction() {
        use crate::actor::{ActorEnvelope, ActorIngress};
        use crate::envelope::{ActionTarget, MutationRequest};
        use crate::ids::{
            ActionId, ActionWindowId, ActorId, ConnectionId, ControllerGeneration, EnvironmentId,
        };
        use crate::local::ForwardedMutation as Built;
        use crate::rights::ActionRight;
        use crate::scalars::{DurationMs, Nullable, U64, Uuid};

        let frame = |rights: &[ActionRight]| {
            ControlFrame::Forwarded(Box::new(Built {
                mutation: MutationRequest {
                    request_id: RequestId::new(1),
                    method: Method::SessionClose.into(),
                    method_version: MethodVersion::V1,
                    action_id: ActionId::new(Uuid::from_bytes([1; 16])),
                    grant_id: Nullable::null(),
                    target: ActionTarget {
                        environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
                        session_id: Nullable::null(),
                        session_epoch: Nullable::null(),
                        application_instance_id: Nullable::null(),
                        agent_binding_revision: Nullable::null(),
                    },
                    expected: ParamsValue::empty(),
                    action_window_id: ActionWindowId::new("device:test").expect("a window"),
                    requested_ttl_ms: DurationMs::new(30_000),
                    params: ParamsValue::empty(),
                },
                actor: ActorEnvelope {
                    actor_id: ActorId::new("device:test").expect("a principal"),
                    ingress: ActorIngress::PairedDevice,
                    device_id: Nullable::null(),
                    grant_id: Nullable::null(),
                    grant_revision: Nullable::null(),
                    controller_generation: ControllerGeneration::new(1),
                    connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
                },
                grant_rights: rights.iter().copied().collect(),
                accepted_deadline_boot_ms: U64::new(5),
                history: None,
                screen_basis: None,
                workflow_run_id: None,
                lease: None,
                items_readable: false,
                file_items_readable: false,
            }))
        };

        let allowed = frame(&[ActionRight::SessionView]);
        let bytes = kr_cbor::to_canonical_vec(&allowed).expect("encodes");
        let decoded: ControlFrame =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("decodes");
        assert_eq!(decoded, allowed);

        let refused =
            kr_cbor::to_canonical_vec(&frame(&[ActionRight::SessionView, ActionRight::VoiceUse]))
                .expect_err("a frame carrying voice.use is not encoded");
        // The refusal's reason is kept in the failure's own field; what the failure says is its
        // rule.
        let reason = match &refused {
            kr_cbor::CborError::Serialize { message } => message.as_str(),
            other => panic!("a refusal to write the frame, not {other}"),
        };
        assert!(reason.contains("never travels to a worker"), "{reason}");

        // Decoding refuses it too, whatever wrote it.
        let read = |rights: &[&'static str]| {
            super::worker_rights::deserialize(serde::de::value::SeqDeserializer::<
                _,
                serde::de::value::Error,
            >::new(rights.iter().copied()))
        };
        assert_eq!(
            read(&["session.view"]).expect("decodes"),
            [ActionRight::SessionView].into_iter().collect()
        );
        let undecoded = read(&["session.view", "voice.use"])
            .expect_err("a set carrying voice.use is not decoded");
        assert!(
            undecoded.to_string().contains("never travels to a worker"),
            "{undecoded}"
        );
    }

    /// A forwarded read without a history scope is the frame a worker of an earlier build reads,
    /// member for member, and a frame such a daemon wrote reads as one without a scope. A scope
    /// round-trips, and an earlier worker could not read it, which is why a daemon asks first.
    #[test]
    fn a_forwarded_read_without_a_scope_is_the_frame_an_earlier_worker_reads() {
        use crate::actor::{ActorEnvelope, ActorIngress};
        use crate::grant::HistoryScope;
        use crate::ids::{ActorId, ControllerGeneration};
        use crate::scalars::{CanonicalSet, Nullable, TimestampMs, U64, Uuid};

        /// The frame as a worker built before scopes travelled declares it.
        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Earlier {
            request: Request,
            actor: ActorEnvelope,
            authority_deadline_boot_ms: Nullable<U64>,
        }

        let read = |history: Option<HistoryScope>| super::ForwardedRequest {
            request: Request {
                request_id: RequestId::new(3),
                method: Method::AgentSnapshot.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::empty(),
            },
            actor: ActorEnvelope {
                actor_id: ActorId::new("device:test").expect("a principal"),
                ingress: ActorIngress::PairedDevice,
                device_id: Nullable::null(),
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                controller_generation: ControllerGeneration::new(1),
                connection_id: crate::ids::ConnectionId::new(Uuid::from_bytes([3; 16])),
            },
            authority_deadline_boot_ms: Nullable::some(U64::new(9)),
            history,
            items_readable: false,
            file_items_readable: false,
        };
        let limits = kr_cbor::Limits::DEFAULT;

        let unscoped = read(None);
        let bytes = kr_cbor::to_canonical_vec(&unscoped).expect("encodes");
        let earlier: Earlier =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("an earlier worker reads it");
        assert_eq!(
            kr_cbor::to_canonical_vec(&earlier).expect("encodes"),
            bytes,
            "no scope, no member"
        );
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(
            decoded, unscoped,
            "an earlier daemon's frame reads as unscoped"
        );

        let scoped = read(Some(HistoryScope {
            lower_bound_ms: Nullable::some(TimestampMs::new(2_000)),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        }));
        let bytes = kr_cbor::to_canonical_vec(&scoped).expect("encodes");
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(decoded, scoped);
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
            "an earlier worker cannot read a scope"
        );
    }

    /// A forwarded mutation without a history scope, and with neither item reach set, is the frame
    /// a worker built before scopes travelled with mutations reads, member for member (the reach
    /// of a link item and of a file item are written only when set, so a worker that knows
    /// neither is not refused every device mutation), and a frame a daemon built before then
    /// wrote reads as one without a scope. A scope round-trips, and such a worker could not read
    /// it, which is why a daemon of level 0.74 or earlier sent one only to a worker that stated it
    /// holds results to a scope.
    #[test]
    fn a_forwarded_mutation_without_a_scope_is_the_frame_an_earlier_worker_reads() {
        use crate::actor::{ActorEnvelope, ActorIngress};
        use crate::envelope::{ActionTarget, MutationRequest};
        use crate::grant::HistoryScope;
        use crate::ids::{
            ActionId, ActionWindowId, ActorId, ConnectionId, ControllerGeneration, EnvironmentId,
        };
        use crate::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64, Uuid};

        /// The frame as a worker built before scopes travelled with mutations declares it.
        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Earlier {
            mutation: MutationRequest,
            actor: ActorEnvelope,
            #[serde(with = "super::worker_rights")]
            grant_rights: CanonicalSet<crate::rights::ActionRight>,
            accepted_deadline_boot_ms: U64,
        }

        let mutation = |history: Option<HistoryScope>| super::ForwardedMutation {
            mutation: MutationRequest {
                request_id: RequestId::new(1),
                method: Method::QuestionAnswer.into(),
                method_version: MethodVersion::V1,
                action_id: ActionId::new(Uuid::from_bytes([1; 16])),
                grant_id: Nullable::null(),
                target: ActionTarget {
                    environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
                    session_id: Nullable::null(),
                    session_epoch: Nullable::null(),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                expected: ParamsValue::empty(),
                action_window_id: ActionWindowId::new("device:test").expect("a window"),
                requested_ttl_ms: DurationMs::new(30_000),
                params: ParamsValue::empty(),
            },
            actor: ActorEnvelope {
                actor_id: ActorId::new("device:test").expect("a principal"),
                ingress: ActorIngress::PairedDevice,
                device_id: Nullable::null(),
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                controller_generation: ControllerGeneration::new(1),
                connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
            },
            grant_rights: CanonicalSet::new(),
            accepted_deadline_boot_ms: U64::new(5),
            history,
            screen_basis: None,
            workflow_run_id: None,
            lease: None,
            items_readable: false,
            file_items_readable: false,
        };
        let limits = kr_cbor::Limits::DEFAULT;

        let unscoped = mutation(None);
        let bytes = kr_cbor::to_canonical_vec(&unscoped).expect("encodes");
        // No scope and neither item reach: no member of any of the three is written, so a worker
        // that knows none of them reads the frame, and its own bytes for it are these.
        let earlier = kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits);
        assert!(
            earlier.is_ok(),
            "an earlier worker reads a frame that says no scope and no item reach: {earlier:?}"
        );
        assert_eq!(
            earlier
                .ok()
                .and_then(|earlier| kr_cbor::to_canonical_vec(&earlier).ok()),
            Some(bytes.clone()),
            "no scope, no member"
        );
        let decoded: super::ForwardedMutation =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(
            decoded, unscoped,
            "an earlier daemon's frame reads as unscoped"
        );

        // A workflow's close names the run it acts for, and a worker from before that member
        // cannot read a frame that does: it is sent only to the worker that started the session.
        let for_a_run = super::ForwardedMutation {
            workflow_run_id: Some(crate::ids::WorkflowRunId::new(Uuid::from_bytes([6; 16]))),
            ..mutation(None)
        };
        let bytes = kr_cbor::to_canonical_vec(&for_a_run).expect("encodes");
        let decoded: super::ForwardedMutation =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(decoded, for_a_run);
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
            "an earlier worker cannot read a frame that names a workflow run"
        );

        for basis in [super::ScreenBasis::Pairing, super::ScreenBasis::Share] {
            let based = super::ForwardedMutation {
                screen_basis: Some(basis),
                workflow_run_id: None,
                ..mutation(None)
            };
            let bytes = kr_cbor::to_canonical_vec(&based).expect("encodes");
            let decoded: super::ForwardedMutation =
                kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
            assert_eq!(decoded, based);
            assert!(
                kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
                "an earlier worker cannot read a frame that says which grant an attach is under"
            );
        }

        let scoped = mutation(Some(HistoryScope {
            lower_bound_ms: Nullable::some(TimestampMs::new(2_000)),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        }));
        let bytes = kr_cbor::to_canonical_vec(&scoped).expect("encodes");
        let decoded: super::ForwardedMutation =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(decoded, scoped);
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
            "an earlier worker cannot read a scope"
        );
    }

    #[test]
    fn a_local_control_frame_round_trips_through_the_canonical_encoding() {
        let frame = ControlFrame::Request(Request {
            request_id: RequestId::new(7),
            method: Method::SessionList.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::empty(),
        });
        let bytes = kr_cbor::to_canonical_vec(&frame).expect("encodes");
        let decoded: ControlFrame =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("decodes");
        assert_eq!(decoded, frame);
    }

    /// The version a build states is the one `packages/protocol/package.json` states, read here as
    /// the JSON document it is rather than as the text the compile-time reading scans.
    #[test]
    fn the_package_version_is_the_one_the_protocol_package_states() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../packages/protocol/package.json"))
                .expect("the manifest is a document");
        let stated = manifest["version"]
            .as_str()
            .expect("the manifest states a version");
        assert_eq!(crate::hello::PACKAGE_VERSION.to_string(), stated);
    }

    /// Below 1.0.0 the minor number is the compatibility level, and from 1.0.0 the major number
    /// is. The patch number never decides, and the answer is the same whichever build asks.
    #[test]
    fn below_one_the_minor_number_is_the_compatibility_level_and_the_patch_never_decides() {
        use crate::hello::PackageVersion as Version;

        let pairs = [
            (Version::new(0, 46, 0), Version::new(0, 46, 3), true),
            (Version::new(0, 46, 2), Version::new(0, 46, 2), true),
            (Version::new(0, 46, 0), Version::new(0, 45, 0), false),
            (Version::new(0, 46, 0), Version::new(0, 47, 0), false),
            (Version::new(1, 2, 0), Version::new(1, 9, 4), true),
            (Version::new(1, 0, 0), Version::new(2, 0, 0), false),
            (Version::new(0, 1, 0), Version::new(1, 1, 0), false),
        ];
        for (one, other, shared) in pairs {
            assert_eq!(one.shares_frames_with(other), shared, "{one} and {other}");
            assert_eq!(other.shares_frames_with(one), shared, "{other} and {one}");
        }
    }

    /// A process states its build in its answer to a hello. The answer of a process of an earlier
    /// build has no such member, and it is read, with no build.
    #[test]
    fn an_answer_to_a_hello_states_the_build_and_an_earlier_build_s_answer_is_read_without_one() {
        use crate::hello::{ActionWindow, ReceiveLimits};
        use crate::identity::{BootIdentity, BootIdentitySource};
        use crate::ids::{ActionWindowId, BootEpoch, BuildId, ConnectionId, EnvironmentId};
        use crate::scalars::{Bytes, CanonicalSet, DurationMs, Nullable, TimestampMs, U64, Uuid};

        let connection_id = ConnectionId::new(Uuid::from_bytes([4; 16]));
        let answer = |build: Option<super::LocalBuild>| {
            ControlFrame::HelloAck(Box::new(super::LocalHelloAck {
                selected_version: crate::hello::PROTOCOL_VERSION,
                role: super::LocalRole::Worker,
                connection_id,
                environment_id: EnvironmentId::new(Uuid::from_bytes([5; 16])),
                boot_identity: BootIdentity {
                    source: BootIdentitySource::LinuxBootId,
                    value: Bytes::new(b"a boot".to_vec()),
                },
                peer: super::LocalPeer {
                    uid: U64::new(501),
                    gid: U64::new(20),
                    pid: Nullable::null(),
                },
                action_window: ActionWindow {
                    action_window_id: ActionWindowId::new("worker:test").expect("a window"),
                    connection_id,
                    boot_epoch: BootEpoch::new(1),
                    issued_at_ms: TimestampMs::new(0),
                    valid_for_ms: DurationMs::new(60_000),
                },
                capabilities: CanonicalSet::new(),
                max_receive: ReceiveLimits::default(),
                build,
            }))
        };
        let read = |frame: &ControlFrame| -> ControlFrame {
            let bytes = kr_cbor::to_canonical_vec(frame).expect("encodes");
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("decodes")
        };

        let stated = answer(Some(super::LocalBuild::this(
            BuildId::new("kr-worker/0.1.0").expect("a build identifier"),
        )));
        assert_eq!(read(&stated), stated);
        let ControlFrame::HelloAck(stated) = stated else {
            unreachable!("built as an answer to a hello");
        };
        assert_eq!(
            stated.build.as_ref().map(|build| build.protocol_version),
            Some(crate::hello::PACKAGE_VERSION)
        );

        // An answer without the member is what a build before it wrote, byte for byte, and it is
        // read with no build.
        let earlier = answer(None);
        let ControlFrame::HelloAck(written) = &earlier else {
            unreachable!("built as an answer to a hello");
        };
        let document = serde_json::to_value(written).expect("a document");
        assert!(document.get("build").is_none(), "{document}");
        let ControlFrame::HelloAck(read_back) = read(&earlier) else {
            panic!("an answer to a hello is read as one");
        };
        assert_eq!(read_back.build, None);
    }

    fn a_hello(origin: Option<BridgeOrigin>) -> LocalHello {
        LocalHello {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: BuildId::new("kr/0.1.0").expect("a build identifier"),
            client: LocalClientKind::Cli,
            capabilities: CanonicalSet::new(),
            max_receive: ReceiveLimits::default(),
            origin,
        }
    }

    /// KR-REQ-03.13: a hello that declares no origin is the frame it always was, and one that
    /// declares an origin carries it and reads back as it was written.
    #[test]
    fn a_hello_without_an_origin_omits_it_and_one_with_an_origin_round_trips() {
        let plain = a_hello(None);
        let document = serde_json::to_value(&plain).expect("a document");
        assert!(document.get("origin").is_none(), "{document}");

        let bridged = a_hello(Some(BridgeOrigin {
            environment_id: EnvironmentId::new(crate::scalars::Uuid::from_bytes([6; 16])),
            ingress: ActorIngress::LocalIpc,
            clipboard_writes: false,
        }));
        let frame = ControlFrame::Hello(bridged.clone());
        let bytes = kr_cbor::to_canonical_vec(&frame).expect("encodes");
        let read: ControlFrame =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("decodes");
        assert_eq!(read, frame);
        let plain_bytes = kr_cbor::to_canonical_vec(&ControlFrame::Hello(plain)).expect("encodes");
        assert!(bytes.len() > plain_bytes.len(), "the origin is on the wire");
    }

    /// KR-REQ-03.13: a hello as a host or worker built before the origin member declares it, member
    /// for member. What an earlier client writes reads here as one that declares no origin; what
    /// this build writes without an origin is the earlier frame, byte for byte; and a hello that
    /// declares one is refused by the earlier build, which is what makes the helper's report of it
    /// necessary.
    #[test]
    fn a_hello_is_read_both_ways_between_a_build_with_an_origin_member_and_one_without() {
        use crate::hello::{ProtocolVersion, ReceiveLimits as Limits};

        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Earlier {
            offered_versions: Vec<ProtocolVersion>,
            build_id: BuildId,
            client: LocalClientKind,
            capabilities: CanonicalSet<crate::ids::CapabilityId>,
            max_receive: Limits,
        }

        let limits = kr_cbor::Limits::DEFAULT;
        let earlier = Earlier {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: BuildId::new("kr/0.1.0").expect("a build identifier"),
            client: LocalClientKind::Cli,
            capabilities: CanonicalSet::new(),
            max_receive: ReceiveLimits::default(),
        };
        let written = kr_cbor::to_canonical_vec(&earlier).expect("encodes");
        let read: LocalHello =
            kr_cbor::from_canonical_slice(&written, &limits).expect("this build reads it");
        assert_eq!(read, a_hello(None), "an earlier client declares no origin");

        let plain = kr_cbor::to_canonical_vec(&a_hello(None)).expect("encodes");
        assert_eq!(plain, written, "no origin, no member: the earlier frame");
        assert_eq!(
            kr_cbor::from_canonical_slice::<Earlier>(&plain, &limits).expect("an earlier build"),
            earlier
        );

        let bridged = kr_cbor::to_canonical_vec(&a_hello(Some(BridgeOrigin {
            environment_id: EnvironmentId::new(crate::scalars::Uuid::from_bytes([6; 16])),
            ingress: ActorIngress::LocalIpc,
            clipboard_writes: false,
        })))
        .expect("encodes");
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bridged, &limits).is_err(),
            "an earlier build cannot read a hello that declares an origin"
        );
    }

    /// KR-REQ-03.13, KR-ACC-021: the one ingress a destination admits an origin for is the locally
    /// authenticated one; every network ingress, a workflow and a plugin are refused.
    #[test]
    fn only_a_local_peer_is_an_admissible_origin() {
        for ingress in ActorIngress::ALL.iter().copied() {
            let origin = BridgeOrigin {
                environment_id: EnvironmentId::new(crate::scalars::Uuid::from_bytes([6; 16])),
                ingress,
                clipboard_writes: true,
            };
            assert_eq!(
                origin.is_admissible(),
                ingress == ActorIngress::LocalIpc,
                "{}",
                ingress.as_str()
            );
        }
    }

    /// A forwarded frame that does not say its caller may read an item is, member for member, the
    /// frame a worker built before the item kind reads, and a frame that says it is one that such
    /// a worker cannot read: which is why a daemon sends the member only to a worker that states
    /// the capability, and never when it is false. A frame without the member reads as false.
    #[test]
    fn a_forwarded_frame_that_does_not_say_items_readable_is_the_frame_an_earlier_worker_reads() {
        use crate::actor::{ActorEnvelope, ActorIngress};
        use crate::ids::{ActorId, ConnectionId, ControllerGeneration};
        use crate::scalars::{Nullable, U64, Uuid};

        /// The frame as a worker built before the item kind declares it.
        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Earlier {
            request: Request,
            actor: ActorEnvelope,
            authority_deadline_boot_ms: Nullable<U64>,
        }

        let read = |items_readable: bool| super::ForwardedRequest {
            request: Request {
                request_id: RequestId::new(3),
                method: Method::QuestionRead.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::empty(),
            },
            actor: ActorEnvelope {
                actor_id: ActorId::new("device:test").expect("a principal"),
                ingress: ActorIngress::PairedDevice,
                device_id: Nullable::null(),
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                controller_generation: ControllerGeneration::new(1),
                connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
            },
            authority_deadline_boot_ms: Nullable::some(U64::new(9)),
            history: None,
            items_readable,
            file_items_readable: false,
        };
        let limits = kr_cbor::Limits::DEFAULT;

        let without = read(false);
        let bytes = kr_cbor::to_canonical_vec(&without).expect("encodes");
        let earlier: Earlier =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("an earlier worker reads it");
        assert_eq!(
            kr_cbor::to_canonical_vec(&earlier).expect("encodes"),
            bytes,
            "false, no member: the bytes are those of an earlier frame"
        );
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert!(!decoded.items_readable, "an absent member reads as false");

        let with = read(true);
        let bytes = kr_cbor::to_canonical_vec(&with).expect("encodes");
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(decoded, with);
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
            "an earlier worker cannot read the member"
        );
    }

    /// The reach of the file form is a member of its own: absent while it is false, so the frame
    /// is the frame a worker built before files were offered reads, and one an earlier worker
    /// cannot read once it is true.
    #[test]
    fn a_forwarded_frame_that_does_not_say_file_items_readable_is_the_frame_an_earlier_worker_reads()
     {
        use crate::actor::{ActorEnvelope, ActorIngress};
        use crate::ids::{ActorId, ConnectionId, ControllerGeneration};
        use crate::scalars::{Nullable, U64, Uuid};

        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Earlier {
            request: Request,
            actor: ActorEnvelope,
            authority_deadline_boot_ms: Nullable<U64>,
        }

        let read = |file_items_readable: bool| super::ForwardedRequest {
            request: Request {
                request_id: RequestId::new(3),
                method: Method::QuestionRead.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::empty(),
            },
            actor: ActorEnvelope {
                actor_id: ActorId::new("device:test").expect("a principal"),
                ingress: ActorIngress::PairedDevice,
                device_id: Nullable::null(),
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                controller_generation: ControllerGeneration::new(1),
                connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
            },
            authority_deadline_boot_ms: Nullable::some(U64::new(9)),
            history: None,
            items_readable: false,
            file_items_readable,
        };
        let limits = kr_cbor::Limits::DEFAULT;

        let without = read(false);
        let bytes = kr_cbor::to_canonical_vec(&without).expect("encodes");
        let earlier = kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits);
        assert!(
            earlier.is_ok(),
            "an earlier worker reads a frame that does not say the member: {earlier:?}"
        );
        assert_eq!(
            earlier
                .ok()
                .and_then(|earlier| kr_cbor::to_canonical_vec(&earlier).ok()),
            Some(bytes.clone()),
            "false, no member: the bytes are those of an earlier frame"
        );
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert!(
            !decoded.file_items_readable,
            "an absent member reads as false"
        );

        let with = read(true);
        let bytes = kr_cbor::to_canonical_vec(&with).expect("encodes");
        let decoded: super::ForwardedRequest =
            kr_cbor::from_canonical_slice(&bytes, &limits).expect("decodes");
        assert_eq!(decoded, with);
        assert!(
            kr_cbor::from_canonical_slice::<Earlier>(&bytes, &limits).is_err(),
            "an earlier worker cannot read the member"
        );
    }
}
