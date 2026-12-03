//! Worker identity: descriptors, the startup rendezvous, the verify challenge and the controller
//! generation token.
//!
//! A worker outlives the control daemon that started it, so the daemon cannot rely on being the
//! parent process, on a file it wrote earlier, or on a process identifier it remembers. Four
//! objects close that gap, and each one is a signature over a domain-separated transcript rather
//! than a fact asserted on the wire.
//!
//! | Object | Who signs | What it settles |
//! | --- | --- | --- |
//! | [`WorkerRendezvous`] | the worker, once, at startup | this process is the worker the controller reserved |
//! | [`WorkerDescriptor`] | nobody; it is published data | where to find a worker and which key answers for it |
//! | [`WorkerVerifyProof`] | the worker, on every challenge | the process answering this endpoint is that worker, now |
//! | [`ControllerGenerationToken`] | the controller | this connection speaks for the current controller generation |
//!
//! The descriptor carries no secret. Its public key is what makes it useful: a client that reads a
//! descriptor still has to challenge the worker before trusting anything else in it, so a stale or
//! planted file cannot direct a client anywhere.

use kr_cbor::CanonicalValue;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hello::ProtocolVersion;
use crate::identity::{BootIdentity, ProcessStartIdentity, WorkerProfile};
use crate::ids::{
    AuthorityRevision, ControllerGeneration, DeviceId, EnvironmentId, GrantId, SessionEpoch,
    SessionId,
};
use crate::project::FilesystemIdentity;
use crate::scalars::{
    AuthorisationKey, CanonicalSet, Nonce256, Nullable, Signature64, TimestampMs, U64, Uuid,
};
use crate::session::DisplayNumber;

/// The domain separating a worker's startup rendezvous.
pub const WORKER_RENDEZVOUS_DOMAIN: &str = "kr-worker/1/rendezvous";

/// The domain separating a worker's answer to a verification challenge.
pub const WORKER_VERIFY_DOMAIN: &str = "kr-worker/1/verify";

/// The domain separating a controller's generation token.
pub const CONTROLLER_GENERATION_DOMAIN: &str = "kr-controller/1/generation";

/// Identifies one spawn reservation.
///
/// The controller records a reservation durably before it starts anything, and exactly one
/// rendezvous per reservation succeeds. A second attempt is rejected, recorded and fences the
/// reservation, because two processes claiming one reservation means the host does not know which
/// of them owns the session.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ReservationId(pub Uuid);

impl ReservationId {
    /// Wraps a raw identifier.
    #[must_use]
    pub const fn new(value: Uuid) -> Self {
        Self(value)
    }

    /// Returns the raw identifier.
    #[must_use]
    pub const fn get(self) -> Uuid {
        self.0
    }
}

impl core::fmt::Display for ReservationId {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, formatter)
    }
}

impl core::str::FromStr for ReservationId {
    type Err = crate::scalars::UuidParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

/// What the controller publishes so a client can reach a worker without asking the controller.
///
/// Section 5 requires this file to be owner-only, published atomically and free of secrets. A
/// filename and a process identifier are hints; the public key here is what a challenge is checked
/// against, and the identity fields are what the challenge's answer must match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerDescriptor {
    /// The session this worker owns.
    pub session_id: SessionId,
    /// The session epoch.
    pub session_epoch: SessionEpoch,
    /// The environment the session belongs to.
    pub environment_id: EnvironmentId,
    /// The local alias.
    pub display_number: DisplayNumber,
    /// The boot the worker started in.
    pub boot_identity: BootIdentity,
    /// The worker process and the kernel's record of when it started.
    pub process_start_identity: ProcessStartIdentity,
    /// The protocol version the worker speaks.
    pub protocol_version: ProtocolVersion,
    /// The worker's private endpoint.
    pub endpoint: String,
    /// The public half of the worker's per-session key. The private half exists only in the
    /// worker's memory.
    pub worker_public_key: AuthorisationKey,
    /// How long the worker's execution context lasts.
    pub worker_profile: WorkerProfile,
    /// When the descriptor was published.
    pub published_at_ms: TimestampMs,
}

/// A worker's startup claim, signed with the key it just generated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerRendezvous {
    /// The reservation this worker was started for.
    pub reservation_id: ReservationId,
    /// The session the reservation allocated.
    pub session_id: SessionId,
    /// The public half of the worker's new per-session key.
    pub worker_public_key: AuthorisationKey,
    /// The boot the worker started in.
    pub boot_identity: BootIdentity,
    /// The worker's own process identity, which the controller compares with what the launcher
    /// reported and with the connecting peer.
    pub process_start_identity: ProcessStartIdentity,
    /// The signature over [`rendezvous_elements`].
    pub signature: Signature64,
}

/// Builds the transcript elements a rendezvous signature covers.
///
/// `CBOR(["kr-worker/1/rendezvous", reservation_id, session_uuid, worker_public_key,
/// boot_identity, process_start_identity])`.
///
/// # Errors
///
/// Returns a CBOR error when a field cannot be represented in KR-CBOR-1.
pub fn rendezvous_elements(
    reservation_id: ReservationId,
    session_id: SessionId,
    worker_public_key: &AuthorisationKey,
    boot_identity: &BootIdentity,
    process_start_identity: &ProcessStartIdentity,
) -> Result<Vec<CanonicalValue>, kr_cbor::CborError> {
    Ok(vec![
        kr_cbor::to_canonical_value(&reservation_id)?,
        kr_cbor::to_canonical_value(&session_id)?,
        kr_cbor::to_canonical_value(worker_public_key)?,
        kr_cbor::to_canonical_value(boot_identity)?,
        kr_cbor::to_canonical_value(process_start_identity)?,
    ])
}

/// A fresh challenge sent to a worker's private endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerVerifyChallenge {
    /// Thirty-two fresh random bytes. A reused challenge proves nothing.
    pub nonce: Nonce256,
}

/// A worker's answer to a challenge.
///
/// The verifier checks the signature against the descriptor's public key **and** compares every
/// identity field with the descriptor. A worker that answers with a different session, epoch, boot
/// or process is not the worker the descriptor named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerVerifyProof {
    /// The session the worker owns.
    pub session_id: SessionId,
    /// The session epoch.
    pub session_epoch: SessionEpoch,
    /// The boot the worker is running in.
    pub boot_identity: BootIdentity,
    /// The worker's process identity.
    pub process_start_identity: ProcessStartIdentity,
    /// The protocol version the worker speaks.
    pub protocol_version: ProtocolVersion,
    /// The endpoint the challenge arrived on.
    pub endpoint: String,
    /// The signature over [`verify_elements`].
    pub signature: Signature64,
}

/// Builds the transcript elements a verification signature covers.
///
/// `CBOR(["kr-worker/1/verify", session_uuid, session_epoch, boot_identity,
/// process_start_identity, protocol_version, endpoint_path, nonce])`.
///
/// # Errors
///
/// Returns a CBOR error when a field cannot be represented in KR-CBOR-1.
pub fn verify_elements(
    session_id: SessionId,
    session_epoch: SessionEpoch,
    boot_identity: &BootIdentity,
    process_start_identity: &ProcessStartIdentity,
    protocol_version: ProtocolVersion,
    endpoint: &str,
    nonce: &Nonce256,
) -> Result<Vec<CanonicalValue>, kr_cbor::CborError> {
    Ok(vec![
        kr_cbor::to_canonical_value(&session_id)?,
        kr_cbor::to_canonical_value(&session_epoch)?,
        kr_cbor::to_canonical_value(boot_identity)?,
        kr_cbor::to_canonical_value(process_start_identity)?,
        kr_cbor::to_canonical_value(&protocol_version)?,
        CanonicalValue::text(endpoint),
        kr_cbor::to_canonical_value(nonce)?,
    ])
}

/// A controller's proof that it speaks for the current generation.
///
/// The nonce comes from the worker, so a token cannot be replayed onto a later connection. A
/// worker accepts its current generation again only after a fresh challenge, which fences that
/// generation's previous connection; it rejects a lower generation outright and requires a
/// strictly higher one from a replacement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControllerGenerationToken {
    /// The environment the controller owns.
    pub environment_id: EnvironmentId,
    /// The generation this controller holds.
    pub generation: ControllerGeneration,
    /// The boot the controller is running in.
    pub boot_identity: BootIdentity,
    /// The challenge the worker issued.
    pub nonce: Nonce256,
    /// The signature over [`generation_elements`].
    pub signature: Signature64,
}

/// Builds the transcript elements a generation token covers.
///
/// `CBOR(["kr-controller/1/generation", environment_id, generation, boot_identity,
/// nonce_from_worker])`.
///
/// # Errors
///
/// Returns a CBOR error when a field cannot be represented in KR-CBOR-1.
pub fn generation_elements(
    environment_id: EnvironmentId,
    generation: ControllerGeneration,
    boot_identity: &BootIdentity,
    nonce: &Nonce256,
) -> Result<Vec<CanonicalValue>, kr_cbor::CborError> {
    Ok(vec![
        kr_cbor::to_canonical_value(&environment_id)?,
        kr_cbor::to_canonical_value(&generation)?,
        kr_cbor::to_canonical_value(boot_identity)?,
        kr_cbor::to_canonical_value(nonce)?,
    ])
}

/// Why a worker refused a controller's generation token.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GenerationRefusal {
    /// The signature did not verify against the controller key recorded at spawn.
    SignatureInvalid,
    /// The token named a different environment.
    WrongEnvironment,
    /// The generation is below the one the worker has already accepted.
    GenerationSuperseded,
    /// The token answered a challenge the worker did not issue.
    StaleChallenge,
    /// The token named a different boot.
    WrongBoot,
}

impl GenerationRefusal {
    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SignatureInvalid => "signature_invalid",
            Self::WrongEnvironment => "wrong_environment",
            Self::GenerationSuperseded => "generation_superseded",
            Self::StaleChallenge => "stale_challenge",
            Self::WrongBoot => "wrong_boot",
        }
    }
}

/// What the controller tells a worker to become, over the private rendezvous channel.
///
/// The job definition that started the worker carries only non-secret facts: the reservation, the
/// rendezvous address and the runtime directory. Everything else arrives here, after the worker
/// has proved which reservation it belongs to, so a creator's environment snapshot never sits in
/// an argument vector or an environment variable where another process could read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerLaunchSpec {
    /// The session the worker will own.
    pub session_id: SessionId,
    /// The session epoch.
    pub session_epoch: SessionEpoch,
    /// The environment the session belongs to.
    pub environment_id: EnvironmentId,
    /// The local alias, which also names the worker's endpoint.
    pub display_number: DisplayNumber,
    /// The create request the controller admitted.
    pub create: crate::session::SessionCreateParams,
    /// The qualified shell package the controller resolved, as an absolute directory.
    ///
    /// Null for a create that launches no managed package. Where it is present the worker launches
    /// that package and no other: the daemon and the worker can be configured with different
    /// package roots, and a session must run the package its create was admitted against rather
    /// than whichever one the worker's own environment would have found.
    pub shell_package: crate::scalars::Nullable<String>,
    /// The controller's public key, recorded so the worker can check generation tokens.
    pub controller_public_key: AuthorisationKey,
    /// The generation that spawned this worker.
    pub controller_generation: ControllerGeneration,
    /// The release string the session reports as its terminal program version.
    pub release: String,
    /// The first snapshot of plugin admissions, whose parts follow this specification on the
    /// same connection before anything else does. The worker reads them before it starts the
    /// shell, so a package admitted at launch is there for the shell's first command.
    pub plugins: crate::admission::AdmissionsHeader,
    /// The environment's privacy state when this worker was launched.
    ///
    /// The worker applies it before it starts its shell. A session created while privacy mode is
    /// on therefore keeps none of its output in the history it retains, from its first byte, and
    /// does not wait for the daemon's next notice to learn that it is private.
    pub privacy: PrivacyLaunch,
    /// Whose environment the variables in the create request are.
    pub environment_origin: EnvironmentOrigin,
    /// The names, and never the values, of the configured variables among those the host gave a
    /// session started with its own environment.
    ///
    /// Empty for a session started with its creator's environment. The worker reads them to say
    /// where each variable came from; the values are already among the create request's.
    pub environment_additions: Vec<String>,
    /// Whether the control daemon that launched this worker tells it what its local owner may do
    /// ([`LocalAccess`]).
    ///
    /// True: the worker serves no local caller a method the host holds to its owner's lease until
    /// the daemon has said so. Absent when false, so a specification from a daemon that does not
    /// tell workers is byte for byte what a worker built before this field reads, and such a
    /// worker serves its local caller as it always did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub holds_local_access: bool,
    /// The command this session's root runs, when the host started the session to run one.
    ///
    /// Absent from the wire when absent, so a specification for an ordinary session is byte for
    /// byte what a worker of an earlier release reads, and a worker of an earlier release that is
    /// sent one refuses the specification instead of starting a shell the command was meant to
    /// replace. The command travels only in the specification, from the daemon's memory to the
    /// worker's claim: it is in no registry row and in no create request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_command: Option<RootCommand>,
    /// The workflow run and node this session was started for, when a workflow started it.
    ///
    /// Absent from the wire when absent. A worker admits a close from a workflow only for a
    /// session whose provenance names the run that closes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowSession>,
    /// The last moment, on the machine's continuous clock since boot, at which the daemon accepted
    /// that this session's root process may be created, when a workflow started the session.
    ///
    /// Absent from the wire when absent. A worker that reaches the moment first starts nothing and
    /// ends the session without a root; it reads the clock where the process is created, after
    /// everything else it prepares. It bounds a command and a shell a workflow node named alike.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_not_after_boot_ms: Option<U64>,
    /// The identities of the directory the session is to start in and of every directory above
    /// it, nearest first, as the daemon read them before it launched this worker.
    ///
    /// Absent from the wire when absent. A worker that is given a chain reads the same chain from
    /// the directory it opens and starts no root shell when the two differ or when it cannot read
    /// its own; a worker that is given none starts in the directory the create named and reads
    /// nothing above it. The whole list travels and never a digest of it, so the worker compares
    /// each identity in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_chain: Option<Vec<FilesystemIdentity>>,
}

/// The command a session's root runs in place of an interactive shell.
///
/// The worker runs `interpreter -c command` with no interactive arguments, in the working
/// directory the create request named, and the session ends with the command: its exit status or
/// its signal is the closure's. `SHELL` names the interpreter, which is the program the worker
/// launches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RootCommand {
    /// The absolute path of the POSIX shell that runs the command line, resolved by the daemon.
    pub interpreter: String,
    /// The command line.
    pub command: String,
}

/// The workflow a session was started for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSession {
    /// The run that started the session.
    pub workflow_run_id: crate::ids::WorkflowRunId,
    /// The node of that run the session belongs to.
    pub node_id: String,
}

/// Whose environment a session's variables are, which decides how the worker labels where they
/// came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentOrigin {
    /// The command line's own environment, which it sends with a session it creates for a person
    /// to see: filtered for the terminal's identity and for reserved variables by the worker.
    CreatorSnapshot,
    /// The environment of the execution context this host runs in, which is what a session no
    /// person's shell stands behind is started with: one an app creates, one created invisibly,
    /// and one a paired device asks for, whose own environment is never used.
    HostContext,
}

/// The environment's privacy state, as a worker is told it when it is launched.
///
/// It is the generation in force and whether privacy mode is on at it, read by the daemon after
/// the worker's claim is accepted and before the specification is sent. A change after that reaches
/// the worker as the daemon's notice of the generation, which the daemon repeats until the worker
/// says its cleanup is complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivacyLaunch {
    /// The generation in force. Nought is an environment that has never turned privacy mode on.
    pub generation: U64,
    /// Whether privacy mode is on at that generation.
    pub enabled: bool,
}

/// What a Windows worker's own check of its host found: whether the control call that names the
/// process at the other end of a Unix-domain socket answers there, and if not, which part of the
/// check stopped.
///
/// A gateway's socket admits a program by the process the system names at its other end, so a host
/// that cannot name one serves no gateway, and a command integration that needs one runs without it.
/// The worker asks once, at its start, and states the answer in its ready report. Each class says
/// what the check met and none says anything of the build beyond that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GatewayPeerCheck {
    /// The control call named the process that connected, and it was the worker itself.
    Passed,
    /// The control call failed: the system answered it with an error.
    CallFailed,
    /// The control call answered and named no process.
    NamesNoProcess,
    /// The control call named a process other than the one that connected.
    NamesOtherProcess,
    /// The check could not set up the socket it asks with: its folder, its path, its bind or its
    /// connection.
    ProbeNotMade,
    /// The check failed in a way that none of the other classes names.
    Other,
}

/// What a worker reports once its root shell is running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerReady {
    /// The session the worker owns.
    pub session_id: SessionId,
    /// The worker's private endpoint.
    pub endpoint: String,
    /// The root shell's process identity.
    pub root_process: ProcessStartIdentity,
    /// The executable actually launched.
    pub shell_path: String,
    /// The geometry the shell started at.
    pub dimensions: crate::session::Dimensions,
    /// The session as this worker describes it once its root shell is running.
    ///
    /// The daemon keeps it from the moment it records the worker, so a read that meets the worker
    /// on its way out is answered from the worker's own words, even where the create that started
    /// the worker stopped waiting before this report arrived.
    // Boxed so the control frame that carries the report is no larger than the others; the wire
    // carries the description itself.
    pub session: Box<crate::session::SessionSummary>,
    /// What this worker's own check of its host found, when it made one in time.
    ///
    /// Absent from the wire when absent: a worker that is not a Windows worker states none, and a
    /// Windows worker whose check had not finished by its bound states none, so the daemon reads
    /// the host as not known and never as passed. The daemon keeps it in memory only, so a daemon
    /// that starts again reads every worker it adopts as not known until that worker starts again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_peer_check: Option<GatewayPeerCheck>,
    /// The identities of the directory the root shell started in and of every directory above it,
    /// nearest first, as the worker read them from the directory it opened before the root shell's
    /// process existed.
    ///
    /// Absent from the wire when absent: a worker that was given no chain to compare reads none,
    /// so the daemon reads a report without it as a start that was not verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_chain: Option<Vec<FilesystemIdentity>>,
}

/// A worker's challenge to a controller that wants to speak for a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerationChallenge {
    /// Thirty-two fresh random bytes, bound to this connection and consumed once.
    pub nonce: Nonce256,
}

/// A worker's answer to a generation token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerationAccepted {
    /// The generation the worker now accepts.
    pub generation: ControllerGeneration,
    /// True when accepting this token fenced an earlier connection of the same generation.
    pub fenced_previous: bool,
}

/// The host's current authority revision, announced to a worker by the controller that holds it.
///
/// Authority revisions are ordered and only the host issues them. A revocation is not complete
/// when the controller records it: it is complete when every worker that could still act on the
/// revoked authority has acknowledged the revision that removed it. Until then the revocation
/// reports `pending` for that worker, or the worker is confirmed ended, which answers the same
/// question a different way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthorityRevisionNotice {
    /// The environment whose authority changed.
    pub environment_id: EnvironmentId,
    /// The revision now in force.
    pub revision: AuthorityRevision,
    /// Whose authority the revisions up to this one withdrew, when the host can name it.
    ///
    /// It is absent from the wire when it is the whole host, which is what a daemon of level 0.74
    /// or earlier always sent a worker that did not state
    /// [`crate::local::AUTHORITY_REVISION_REACH`]. This release's daemon names the reach to every
    /// worker, because every worker of a level it retains states it.
    #[serde(default, skip_serializing_if = "RevisionReach::is_host")]
    pub reach: RevisionReach,
    /// How many names of this revision's fence evidence the daemon already has.
    ///
    /// Nought asks for the first page, which is what a first announcement is. An announcement that
    /// carries more is asking for the rest of what the previous answer said remained, from the
    /// name after the last one it carried.
    ///
    /// It is absent from the wire when it is nought, so an announcement that asks for a first page
    /// is byte for byte what a worker built before paging existed expects. A daemon only ever
    /// sends a continuation to a worker whose own answer reported names remaining, and a worker
    /// that reports no evidence at all never does.
    #[serde(default, skip_serializing_if = "is_first_page")]
    pub evidence_from: u64,
}

/// Returns whether this is a request for the first page of fence evidence.
fn is_first_page(evidence_from: &u64) -> bool {
    *evidence_from == 0
}

/// How many grants and devices together a revision's reach may name.
///
/// It is the most members one list of a control frame may hold, so a notice at the bound is one
/// the receiving end reads. A delegation tree cannot hold more grants than this, so what one
/// revocation withdraws is named in full, grant by grant.
pub const MAX_REVISION_REACH_NAMES: usize = 4_096;

const _: () = assert!(
    MAX_REVISION_REACH_NAMES <= kr_cbor::Limits::DEFAULT.max_collection_len,
    "a notice at the bound must be one a control frame can carry"
);

/// How many grants and devices a worker keeps for the reaches of the announcements it was refused,
/// joined, before it fences every caller under a grant instead. It only bounds a worker's memory:
/// each announcement carries at most [`MAX_REVISION_REACH_NAMES`], so it takes more than sixteen
/// refused announcements of a full reach each to pass it.
pub const MAX_OWED_REACH_NAMES: usize = 16 * MAX_REVISION_REACH_NAMES;

/// Whose authority the revisions after one revision withdrew.
///
/// A revision invalidates the host's dispatch leases wholesale, but what it takes away from a
/// session's workers is the authority held under the grants and by the devices it withdrew. A
/// worker fences the input of the callers a reach names and leaves every other caller's, so one
/// device's own grant changes do not take the input lease another device holds.
///
/// A reach describes the revisions after [`Self::Within::since`] up to the notice's own, and a
/// worker applies it only when it has fenced every revision up to `since`: it has acknowledged
/// `since` or a later one. A worker that missed an earlier revision, or has acknowledged none,
/// fences every caller acting under a grant, as it does for [`Self::Host`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RevisionReach {
    /// Any authority the host holds, or authority the host cannot name.
    #[default]
    Host,
    /// Only the authority held under these grants and by these devices.
    Within {
        /// The last revision before the ones this describes, which the worker must have fenced.
        since: AuthorityRevision,
        /// The grants the revisions withdrew that can hold an input lease or the size of the
        /// session, with everything delegated from them that anyone held.
        grants: CanonicalSet<GrantId>,
        /// The devices the revisions withdrew.
        devices: CanonicalSet<DeviceId>,
    },
}

impl RevisionReach {
    /// Returns whether this is the whole host, the reach that is not sent.
    #[must_use]
    pub const fn is_host(&self) -> bool {
        matches!(self, Self::Host)
    }

    /// Returns the reach a worker that has acknowledged `held` applies to the announcement of
    /// `revision`: this one when it describes only revisions the worker has not fenced, and the
    /// whole host's otherwise.
    #[must_use]
    pub fn applied_by_a_worker_at(
        &self,
        held: Option<AuthorityRevision>,
        revision: AuthorityRevision,
    ) -> &Self {
        const HOST: &RevisionReach = &RevisionReach::Host;
        match (self, held) {
            (Self::Within { since, .. }, Some(held))
                if since.get() < revision.get() && held.get() >= since.get() =>
            {
                self
            }
            _ => HOST,
        }
    }

    /// Returns whether a caller acting under `grant_id`, or from `device_id`, is within this
    /// reach. A caller that carries neither is within every reach.
    #[must_use]
    pub fn names(&self, grant_id: Option<GrantId>, device_id: Option<DeviceId>) -> bool {
        match self {
            Self::Host => true,
            Self::Within {
                grants, devices, ..
            } => {
                (grant_id.is_none() && device_id.is_none())
                    || grant_id.is_some_and(|grant| grants.contains(&grant))
                    || device_id.is_some_and(|device| devices.contains(&device))
            }
        }
    }

    /// Returns what a worker owes for this reach and then also for `later`, the reach of a later
    /// revision it was refused: the reach of both, or the whole host when they do not join up.
    ///
    /// They join when `later` describes everything after the revision this one ends at, so the
    /// union describes every revision from the earlier `since` to the later one; a gap between
    /// them is a revision whose reach nothing here names.
    #[must_use]
    pub fn then(&self, ends_at: AuthorityRevision, later: &Self) -> Self {
        let (
            Self::Within {
                since: first,
                grants,
                devices,
            },
            Self::Within {
                since: second,
                grants: more_grants,
                devices: more_devices,
            },
        ) = (self, later)
        else {
            return Self::Host;
        };
        if second.get() > ends_at.get() {
            return Self::Host;
        }
        let grants: CanonicalSet<GrantId> =
            grants.iter().chain(more_grants.iter()).copied().collect();
        let devices: CanonicalSet<DeviceId> =
            devices.iter().chain(more_devices.iter()).copied().collect();
        if grants.len() + devices.len() > MAX_OWED_REACH_NAMES {
            return Self::Host;
        }
        Self::Within {
            since: AuthorityRevision::new(first.get().min(second.get())),
            grants,
            devices,
        }
    }
}

/// A worker's acknowledgement that it is acting under an authority revision.
///
/// Section 9 makes the acknowledgement two statements rather than one: the revision is installed,
/// **and** the undispatched actions it affects have been rejected or fenced. The two lists are
/// therefore part of the acknowledgement rather than something a caller has to ask for
/// afterwards. An action whose dispatch transition had already won the serial race is named in
/// `possibly_executed`.
///
/// The evidence defaults to absent on the wire. A worker keeps running across a controller
/// replacement, so during an update a new daemon can be talking to a worker built before the
/// evidence existed, and architecture decision C keeps local support until the last such worker
/// exits. Defaulting lets that worker's two-field acknowledgement decode instead of failing the
/// revocation outright, and the daemon can still tell it apart from a worker whose fence found
/// nothing, because absent and empty are different values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthorityRevisionAck {
    /// The session that acknowledged it.
    pub session_id: SessionId,
    /// The revision the worker now holds.
    pub revision: AuthorityRevision,
    /// What the fence did, when this worker reports it.
    ///
    /// Absent is not the same as empty. Empty says the fence ran and found nothing; absent says
    /// this worker does not report fence evidence at all, and a daemon that read the two the same
    /// way would call a revocation complete on the strength of a worker that never said so.
    #[serde(default)]
    pub fence: Option<crate::action::FenceEvidence>,
}

/// What a host's local owner may do at a session, as the control daemon last told its worker.
///
/// On a host that is exclusively organisation-managed the local owner answers to a membership
/// lease like a member (section 17), and the worker, which serves a local caller directly, holds
/// the methods the host holds to that lease until the lease's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalBound {
    /// No lease is needed: the host is not exclusively organisation-managed.
    Open,
    /// The host is exclusively organisation-managed and no lease of its own key is live.
    Closed,
    /// The host is exclusively organisation-managed and one lease of its own key is live. The two
    /// ends are that lease's, together: the worker refuses at the earlier of them.
    Until {
        /// The lease's end on the machine's continuous clock, in milliseconds since this boot.
        boot_deadline_ms: U64,
        /// The lease's end in UTC milliseconds, decided through the worker's time contract.
        utc_deadline_ms: U64,
    },
}

/// The control daemon's statement of [`LocalBound`], on its authority connection to a worker.
///
/// Sent to every worker of a level this release retains, each of which states
/// [`crate::local::LOCAL_ACCESS`]: a worker built before the statement ends a connection that
/// carries a frame it cannot read, so a daemon of level 0.74 or earlier sent it only to a worker
/// that stated it. The sequence rises within one controller generation, and a frame of a newer
/// generation replaces the state whatever its sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalAccess {
    /// Which statement this is, within the generation that sent it.
    pub sequence: U64,
    /// What the local owner may do.
    pub bound: LocalBound,
}

/// A worker's acknowledgement of [`LocalAccess`]: the sequence of the statement it now holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalAccessAck {
    /// The sequence the worker holds, which is the frame's own or the higher one it already held.
    pub sequence: U64,
}

/// How a worker's execution context is bound, as recorded in the registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerBinding {
    /// How long the execution context lasts.
    pub profile: WorkerProfile,
    /// The boot the worker is bound to.
    pub boot_identity: BootIdentity,
    /// The login-session generation a desktop-bound worker is bound to. A headless worker is not
    /// bound to a login session, and states that with a null rather than a placeholder number.
    pub login_generation: Nullable<U64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::ParamsValue;
    use crate::identity::{BootIdentitySource, ProcessStartSource};
    use crate::scalars::Bytes;

    fn boot() -> BootIdentity {
        BootIdentity {
            source: BootIdentitySource::LinuxBootId,
            value: Bytes::new(b"boot".to_vec()),
        }
    }

    fn start() -> ProcessStartIdentity {
        ProcessStartIdentity::new(11, ProcessStartSource::LinuxProcStat, 22)
    }

    #[test]
    fn each_transcript_starts_with_its_own_domain() {
        assert_eq!(WORKER_RENDEZVOUS_DOMAIN, "kr-worker/1/rendezvous");
        assert_eq!(WORKER_VERIFY_DOMAIN, "kr-worker/1/verify");
        assert_eq!(CONTROLLER_GENERATION_DOMAIN, "kr-controller/1/generation");
    }

    #[test]
    fn transcript_elements_are_in_the_specified_order() {
        let key = AuthorisationKey::from_bytes([7; 32]);
        let elements = rendezvous_elements(
            ReservationId::new(Uuid::NIL),
            SessionId::new(Uuid::NIL),
            &key,
            &boot(),
            &start(),
        )
        .expect("encodes");
        assert_eq!(elements.len(), 5);
        assert_eq!(elements[2], kr_cbor::to_canonical_value(&key).expect("key"));

        let nonce = Nonce256::from_bytes([3; 32]);
        let verify = verify_elements(
            SessionId::new(Uuid::NIL),
            SessionEpoch::V1,
            &boot(),
            &start(),
            crate::hello::PROTOCOL_VERSION,
            "/run/w1.sock",
            &nonce,
        )
        .expect("encodes");
        assert_eq!(verify.len(), 7);
        assert_eq!(verify[5], CanonicalValue::text("/run/w1.sock"));
        assert_eq!(
            verify[6],
            kr_cbor::to_canonical_value(&nonce).expect("nonce")
        );

        let generation = generation_elements(
            EnvironmentId::new(Uuid::NIL),
            ControllerGeneration::new(4),
            &boot(),
            &nonce,
        )
        .expect("encodes");
        assert_eq!(generation.len(), 4);
    }

    /// A ready report carries its worker's own description of the session, and a report without
    /// one is refused. The report passes only between a daemon and the worker it started from its
    /// own installation, so no report of another shape reaches a reader.
    #[test]
    fn a_ready_report_carries_its_workers_description_of_its_session() {
        use crate::session::{Dimensions, SessionSummary};

        let session_id = SessionId::new(Uuid::from_bytes([9; 16]));
        let described = a_session_summary(session_id);
        let report = |described: Option<&SessionSummary>| {
            let mut entries = vec![
                ("session_id".to_owned(), encoded(&session_id)),
                ("endpoint".to_owned(), CanonicalValue::text("/run/w1.sock")),
                ("root_process".to_owned(), encoded(&start())),
                ("shell_path".to_owned(), CanonicalValue::text("/bin/sh")),
                ("dimensions".to_owned(), encoded(&Dimensions::new(80, 24))),
            ];
            entries.extend(described.map(|described| ("session".to_owned(), encoded(described))));
            ParamsValue::new(CanonicalValue::Map(
                kr_cbor::CanonicalMap::from_entries(entries).expect("a report's members"),
            ))
        };

        let with = report(Some(&described));
        let read: WorkerReady = with
            .to_typed()
            .expect("a report with its worker's description reads");
        assert_eq!(
            ParamsValue::from_typed(&read).expect("encodes"),
            with,
            "and writes back as it came"
        );
        assert!(
            report(None).to_typed::<WorkerReady>().is_err(),
            "a report without its worker's description is refused"
        );
    }

    /// The classes of the peer check and the word each is written as.
    const PEER_CHECK_WORDS: [(GatewayPeerCheck, &str); 6] = [
        (GatewayPeerCheck::Passed, "passed"),
        (GatewayPeerCheck::CallFailed, "call_failed"),
        (GatewayPeerCheck::NamesNoProcess, "names_no_process"),
        (GatewayPeerCheck::NamesOtherProcess, "names_other_process"),
        (GatewayPeerCheck::ProbeNotMade, "probe_not_made"),
        (GatewayPeerCheck::Other, "other"),
    ];

    /// A running session as its worker describes it.
    fn a_session_summary(session_id: SessionId) -> crate::session::SessionSummary {
        use crate::identity::DesktopBinding;
        use crate::session::{Dimensions, SessionState, SessionSummary, ShellMode};

        SessionSummary {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: EnvironmentId::new(Uuid::from_bytes([8; 16])),
            display_number: DisplayNumber::new(1),
            state: SessionState::Live,
            shell_mode: ShellMode::NativeCompat,
            shell_path: "/bin/sh".to_owned(),
            cwd: "/work".to_owned(),
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1),
            dimensions: Dimensions::new(80, 24),
            attachment_count: U64::ZERO,
            application_state: Nullable::null(),
            root_process: Nullable::some(start()),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        }
    }

    /// A ready report that states `check`, as a worker writes it.
    fn a_ready_report(check: Option<GatewayPeerCheck>) -> WorkerReady {
        let session_id = SessionId::new(Uuid::from_bytes([9; 16]));
        WorkerReady {
            session_id,
            endpoint: "/run/w1.sock".to_owned(),
            root_process: start(),
            shell_path: "/bin/sh".to_owned(),
            dimensions: crate::session::Dimensions::new(80, 24),
            session: Box::new(a_session_summary(session_id)),
            gateway_peer_check: check,
            start_chain: None,
        }
    }

    /// The members of `report` as they stand on the wire, and the report's wire value with the
    /// member `name` set to `value` as a writer that states it would write it.
    fn written_with(report: &WorkerReady, name: &str, value: CanonicalValue) -> ParamsValue {
        let CanonicalValue::Map(written) = encoded(report) else {
            panic!("a report is a map of its members");
        };
        let mut entries: Vec<_> = written
            .into_entries()
            .into_iter()
            .filter(|(key, _)| key != name)
            .collect();
        entries.push((name.to_owned(), value));
        ParamsValue::new(CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries(entries).expect("a report's members"),
        ))
    }

    /// A worker states the class of its peer check as the word of that class, and a daemon reads
    /// the same class back: each class is one word on the wire and the member is the report's own.
    #[test]
    fn a_ready_report_that_states_the_peer_check_round_trips() {
        for (class, word) in PEER_CHECK_WORDS {
            let report = a_ready_report(Some(class));
            let written = ParamsValue::from_typed(&report).expect("the report encodes");
            let CanonicalValue::Map(members) = written.clone().into_value() else {
                panic!("a report is a map of its members");
            };
            assert_eq!(
                members.get("gateway_peer_check"),
                Some(&CanonicalValue::text(word)),
                "the class {class:?} is written as {word}"
            );
            let read: WorkerReady = written
                .to_typed()
                .expect("a report that states a class reads");
            assert_eq!(
                read, report,
                "the class {word} comes back as it was written"
            );
        }
    }

    /// A report that does not state the check, from a worker that made none or whose probe was cut,
    /// leaves the member out of the wire and reads with it unset, so the daemon takes it as not
    /// known.
    #[test]
    fn a_ready_report_without_it_decodes_with_it_unset() {
        let report = a_ready_report(None);
        let written = ParamsValue::from_typed(&report).expect("the report encodes");
        let CanonicalValue::Map(members) = written.clone().into_value() else {
            panic!("a report is a map of its members");
        };
        assert!(
            members.get("gateway_peer_check").is_none(),
            "an unset member is left out of the wire"
        );
        let read: WorkerReady = written.to_typed().expect("a report without it reads");
        assert_eq!(read.gateway_peer_check, None);
    }

    /// A start chain of `len` identities, nearest first, each of the widest numbers.
    fn a_start_chain(len: u64) -> Vec<FilesystemIdentity> {
        (0..len)
            .map(|index| FilesystemIdentity {
                device: U64::new(u64::MAX - index),
                file_id: U64::new(u64::MAX - 2 * index),
            })
            .collect()
    }

    /// KR-REQ-14.32: a start chain is written and read as the list it is: in its order and with
    /// every repeat of an identity (a folder that a mount shows at two places stands twice), in a
    /// ready report and in a launch specification.
    #[test]
    fn a_start_chain_with_a_repeated_identity_is_written_and_read_unchanged() {
        let mut chain = a_start_chain(3);
        chain.insert(1, chain[0]);
        assert_eq!(chain[0], chain[1], "the chain repeats its first identity");

        let mut report = a_ready_report(None);
        report.start_chain = Some(chain.clone());
        assert_eq!(
            serde_json::to_value(&report).expect("encodes")["start_chain"]
                .as_array()
                .map(Vec::len),
            Some(4),
            "the repeat is on the wire"
        );
        let read: WorkerReady = ParamsValue::from_typed(&report)
            .expect("the report encodes")
            .to_typed()
            .expect("the report reads");
        assert_eq!(read.start_chain, Some(chain.clone()));

        let launch = WorkerLaunchSpec {
            start_chain: Some(chain.clone()),
            ..specification(PrivacyLaunch {
                generation: U64::new(0),
                enabled: false,
            })
        };
        let back: WorkerLaunchSpec = ParamsValue::from_typed(&launch)
            .expect("the specification encodes")
            .to_typed()
            .expect("the specification reads");
        assert_eq!(back.start_chain, Some(chain));
    }

    /// The report as a worker of the release before the start chain reads it: every member of
    /// today's report but that one, and no member it does not know.
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct EarlierWorkerReady {
        session_id: SessionId,
        endpoint: String,
        root_process: ProcessStartIdentity,
        shell_path: String,
        dimensions: crate::session::Dimensions,
        session: Box<crate::session::SessionSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway_peer_check: Option<GatewayPeerCheck>,
    }

    /// The launch specification as a worker of the release before the start chain reads it: every
    /// member of today's specification but that one, and no member it does not know.
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct EarlierWorkerLaunchSpec {
        session_id: SessionId,
        session_epoch: SessionEpoch,
        environment_id: EnvironmentId,
        display_number: DisplayNumber,
        create: crate::session::SessionCreateParams,
        shell_package: crate::scalars::Nullable<String>,
        controller_public_key: AuthorisationKey,
        controller_generation: ControllerGeneration,
        release: String,
        plugins: crate::admission::AdmissionsHeader,
        privacy: PrivacyLaunch,
        environment_origin: EnvironmentOrigin,
        environment_additions: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        holds_local_access: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root_command: Option<RootCommand>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow: Option<WorkflowSession>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_not_after_boot_ms: Option<U64>,
    }

    /// KR-REQ-14.32: a ready report and a launch specification state the start chain only when
    /// there is one, as a list of identities nearest first with each number a decimal string, and
    /// read it back as it was written; without one the member is left out, the report is the one a
    /// worker of the release before reads, and a reader of that release refuses a report that
    /// states it.
    #[test]
    fn a_start_chain_is_on_the_wire_only_when_there_is_one() {
        let mut report = a_ready_report(None);
        let without = ParamsValue::from_typed(&report).expect("the report encodes");
        let CanonicalValue::Map(members) = without.clone().into_value() else {
            panic!("a report is a map of its members");
        };
        assert!(
            members.get("start_chain").is_none(),
            "an unset member is left out"
        );
        without
            .to_typed::<EarlierWorkerReady>()
            .expect("a report without the chain is the earlier release's");
        assert_eq!(
            serde_json::to_value(&report)
                .expect("encodes")
                .get("start_chain"),
            None
        );

        report.start_chain = Some(a_start_chain(2));
        let with = ParamsValue::from_typed(&report).expect("the report encodes");
        assert_eq!(
            serde_json::to_value(&report).expect("encodes")["start_chain"],
            serde_json::json!([
                { "device": "18446744073709551615", "file_id": "18446744073709551615" },
                { "device": "18446744073709551614", "file_id": "18446744073709551613" },
            ])
        );
        let read: WorkerReady = with.to_typed().expect("a report with the chain reads");
        assert_eq!(read, report, "and it comes back as it was written");
        assert!(
            with.to_typed::<EarlierWorkerReady>().is_err(),
            "a reader of the release before refuses the member"
        );

        let ordinary = specification(PrivacyLaunch {
            generation: U64::new(0),
            enabled: false,
        });
        assert!(
            serde_json::to_value(&ordinary)
                .expect("encodes")
                .get("start_chain")
                .is_none(),
            "a specification without the chain leaves the member out"
        );
        ParamsValue::from_typed(&ordinary)
            .expect("the specification encodes")
            .to_typed::<EarlierWorkerLaunchSpec>()
            .expect("a specification without the chain is the earlier release's");
        let chained = WorkerLaunchSpec {
            start_chain: Some(a_start_chain(3)),
            ..ordinary
        };
        let json = serde_json::to_value(&chained).expect("encodes");
        assert_eq!(
            json["start_chain"],
            serde_json::json!([
                { "device": "18446744073709551615", "file_id": "18446744073709551615" },
                { "device": "18446744073709551614", "file_id": "18446744073709551613" },
                { "device": "18446744073709551613", "file_id": "18446744073709551611" },
            ])
        );
        let back: WorkerLaunchSpec = serde_json::from_value(json).expect("decodes");
        assert_eq!(back, chained);
        assert!(
            ParamsValue::from_typed(&chained)
                .expect("the specification encodes")
                .to_typed::<EarlierWorkerLaunchSpec>()
                .is_err(),
            "a reader of the release before refuses the member in the specification"
        );
    }

    /// KR-REQ-14.32: a ready report with the longest chain a climb makes, 257 identities of the
    /// widest numbers (the start and the most parents a climb makes), encodes as one control frame
    /// with its strings at each of three stated sizes, and so does a launch specification with
    /// such a chain and no integration. The sizes are inputs of this case: `endpoint` and
    /// `shell_path` of 4,096 bytes, of 1,024 bytes, and of 32,767 UTF-16 units written as the
    /// longest UTF-8 (each unit a three-byte character); and the session summary's `shell_path`
    /// and `cwd` of the same size as those two. Every other string is as the report fixture has it.
    #[test]
    fn a_ready_report_with_the_longest_chain_and_selected_inputs_encodes() {
        use crate::frame::{FrameCodec, StreamKind};
        use crate::limits::MAX_CONTROL_FRAME_LEN;

        let codec = FrameCodec::new(StreamKind::Control);
        let legs = [
            ("4,096 bytes", format!("/{}", "p".repeat(4_095))),
            ("1,024 bytes", format!("/{}", "p".repeat(1_023))),
            (
                "32,767 UTF-16 units of three bytes each",
                "\u{20AC}".repeat(32_767),
            ),
        ];
        let mut report = a_ready_report(None);
        report.start_chain = Some(a_start_chain(257));
        for (leg, text) in legs {
            report.endpoint.clone_from(&text);
            report.shell_path.clone_from(&text);
            report.session.shell_path.clone_from(&text);
            report.session.cwd.clone_from(&text);
            let frame = codec
                .encode_message(&crate::envelope::ControlFrame::WorkerReady(report.clone()))
                .expect("the report encodes as one control frame");
            assert!(
                frame.len() <= MAX_CONTROL_FRAME_LEN,
                "{leg}: {} bytes against {MAX_CONTROL_FRAME_LEN}",
                frame.len()
            );
        }

        let chained = WorkerLaunchSpec {
            start_chain: report.start_chain.clone(),
            ..specification(PrivacyLaunch {
                generation: U64::new(0),
                enabled: false,
            })
        };
        let launch = codec
            .encode_message(&crate::envelope::ControlFrame::LaunchSpec(Box::new(
                chained,
            )))
            .expect("the specification encodes as one control frame");
        assert!(
            launch.len() <= MAX_CONTROL_FRAME_LEN,
            "{} bytes",
            launch.len()
        );
    }

    /// A member stated as null is refused for what it is, a member the decoder would write
    /// differently, and not as an unknown member: the member is known and is left out when unset.
    #[test]
    fn a_peer_check_stated_as_null_is_refused_as_non_canonical() {
        let stated = written_with(
            &a_ready_report(None),
            "gateway_peer_check",
            CanonicalValue::Null,
        );
        assert!(
            matches!(
                stated.to_typed::<WorkerReady>(),
                Err(kr_cbor::CborError::NonCanonical)
            ),
            "null is refused as non-canonical: {:?}",
            stated.to_typed::<WorkerReady>().err()
        );
    }

    /// A class that no reader knows is refused, so a new class is a change of the level and no
    /// reader takes a word it cannot name for one it can.
    #[test]
    fn an_unknown_class_is_refused() {
        let stated = written_with(
            &a_ready_report(None),
            "gateway_peer_check",
            CanonicalValue::text("unsupported_build"),
        );
        assert!(
            matches!(
                stated.to_typed::<WorkerReady>(),
                Err(kr_cbor::CborError::Deserialize { .. })
            ),
            "a class that is not one of the six is refused as a value the type does not take: {:?}",
            stated.to_typed::<WorkerReady>().err()
        );
    }

    /// `value` as KR-CBOR-1 writes it.
    fn encoded(value: &impl Serialize) -> CanonicalValue {
        kr_cbor::to_canonical_value(value).expect("encodes")
    }

    /// A launch specification as the daemon sends it, under `privacy`.
    fn specification(privacy: PrivacyLaunch) -> WorkerLaunchSpec {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([2; 16]));
        WorkerLaunchSpec {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: DisplayNumber::new(1),
            create: crate::session::SessionCreateParams {
                environment_id,
                presentation: crate::session::Presentation::Invisible,
                shell: Nullable::null(),
                shell_mode: crate::session::ShellMode::NativeCompat,
                cwd: Nullable::some("/".to_owned()),
                dimensions: Nullable::null(),
                worker_profile: WorkerProfile::HeadlessUser,
                environment_snapshot: Vec::new(),
                palette: Nullable::null(),
                launch_profile: crate::session::LaunchProfile::default(),
                terminal: Nullable::null(),
            },
            shell_package: Nullable::null(),
            controller_public_key: AuthorisationKey::from_bytes([3; 32]),
            controller_generation: ControllerGeneration::new(1),
            release: "0".to_owned(),
            plugins: crate::admission::AdmissionsHeader {
                frame: crate::admission::FrameId {
                    generation: ControllerGeneration::new(1),
                    revision: U64::new(1),
                    round: U64::new(1),
                },
                parts: 1,
            },
            privacy,
            environment_origin: EnvironmentOrigin::CreatorSnapshot,
            environment_additions: Vec::new(),
            holds_local_access: false,
            root_command: None,
            workflow: None,
            start_not_after_boot_ms: None,
            start_chain: None,
        }
    }

    /// A launch specification carries the privacy state its worker starts under, a specification
    /// without it is refused, and so is one that says more of it than a worker understands. A
    /// daemon speaks only to workers of its own release, so no specification of another shape
    /// reaches a worker.
    /// A specification for an ordinary session has none of the command, workflow and start-bound
    /// members, so it is the specification a worker of an earlier release reads; one that carries
    /// any is refused by such a worker rather than started as the shell it was meant to replace.
    #[test]
    fn a_command_and_its_workflow_are_on_the_wire_only_when_there_is_one() {
        use super::{RootCommand, WorkflowSession};

        let ordinary = specification(PrivacyLaunch {
            generation: U64::new(0),
            enabled: false,
        });
        let json = serde_json::to_value(&ordinary).expect("encodes");
        assert!(json.get("root_command").is_none(), "{json}");
        assert!(json.get("workflow").is_none(), "{json}");
        assert!(json.get("start_not_after_boot_ms").is_none(), "{json}");

        let command = WorkerLaunchSpec {
            root_command: Some(RootCommand {
                interpreter: "/bin/sh".to_owned(),
                command: "exit 3".to_owned(),
            }),
            workflow: Some(WorkflowSession {
                workflow_run_id: crate::ids::WorkflowRunId::new(crate::scalars::Uuid::from_bytes(
                    [4; 16],
                )),
                node_id: "tests".to_owned(),
            }),
            start_not_after_boot_ms: Some(U64::new(9)),
            ..ordinary.clone()
        };
        let json = serde_json::to_value(&command).expect("encodes");
        assert_eq!(json["root_command"]["interpreter"], "/bin/sh");
        assert_eq!(json["workflow"]["node_id"], "tests");
        assert_eq!(json["start_not_after_boot_ms"], "9");
        let back: WorkerLaunchSpec = serde_json::from_value(json).expect("decodes");
        assert_eq!(back, command);
    }

    #[test]
    fn a_launch_specification_carries_the_privacy_state_its_worker_starts_under() {
        let private = specification(PrivacyLaunch {
            generation: U64::new(3),
            enabled: true,
        });
        let json = serde_json::to_value(&private).expect("encodes");
        assert_eq!(
            json["privacy"],
            serde_json::json!({ "generation": "3", "enabled": true })
        );
        let back: WorkerLaunchSpec = serde_json::from_value(json.clone()).expect("decodes");
        assert_eq!(back, private);

        let mut without = json.clone();
        without
            .as_object_mut()
            .expect("an object")
            .remove("privacy");
        assert!(
            serde_json::from_value::<WorkerLaunchSpec>(without).is_err(),
            "a specification that says nothing of privacy mode is refused"
        );
        let mut more = json;
        more["privacy"]["reason"] = serde_json::json!("because");
        assert!(
            serde_json::from_value::<WorkerLaunchSpec>(more).is_err(),
            "so is one that says more than a worker reads"
        );

        // The same on the wire a worker reads it from.
        let wire = ParamsValue::from_typed(&private).expect("encodes");
        assert_eq!(wire.to_typed::<WorkerLaunchSpec>().expect("reads"), private);
        let CanonicalValue::Map(map) = encoded(&private) else {
            panic!("a specification is a map");
        };
        let entries: Vec<_> = map
            .into_entries()
            .into_iter()
            .filter(|(name, _)| name != "privacy")
            .collect();
        let without = ParamsValue::new(CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries(entries).expect("the members"),
        ));
        assert!(
            without.to_typed::<WorkerLaunchSpec>().is_err(),
            "on the wire too"
        );
        let CanonicalValue::Map(map) = encoded(&private) else {
            panic!("a specification is a map");
        };
        let entries: Vec<_> = map
            .into_entries()
            .into_iter()
            .map(|(name, value)| match (name.as_str(), value) {
                ("privacy", CanonicalValue::Map(inner)) => {
                    let mut members = inner.into_entries();
                    members.push(("reason".to_owned(), CanonicalValue::text("because")));
                    (
                        name,
                        CanonicalValue::Map(
                            kr_cbor::CanonicalMap::from_entries(members).expect("the members"),
                        ),
                    )
                }
                (_, value) => (name, value),
            })
            .collect();
        let more = ParamsValue::new(CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries(entries).expect("the members"),
        ));
        assert!(
            more.to_typed::<WorkerLaunchSpec>().is_err(),
            "and one that says more than a worker reads, on the wire too"
        );

        // Privacy mode off at a later generation is as much a state as on, and travels the same.
        let off = specification(PrivacyLaunch {
            generation: U64::new(2),
            enabled: false,
        });
        assert_eq!(
            ParamsValue::from_typed(&off)
                .expect("encodes")
                .to_typed::<WorkerLaunchSpec>()
                .expect("reads"),
            off
        );
    }

    fn reach(since: u64, grants: &[u8], devices: &[u8]) -> RevisionReach {
        RevisionReach::Within {
            since: AuthorityRevision::new(since),
            grants: grants
                .iter()
                .map(|byte| GrantId::new(Uuid::from_bytes([*byte; 16])))
                .collect(),
            devices: devices
                .iter()
                .map(|byte| DeviceId::new(Uuid::from_bytes([*byte; 16])))
                .collect(),
        }
    }

    /// A worker built before a revision's reach existed reads this notice, and ends the link of a
    /// frame with a member it does not know: the whole host's reach is therefore not on the wire
    /// at all, and a notice that names one round-trips.
    #[test]
    fn a_notice_of_the_whole_host_is_what_an_earlier_worker_reads() {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([7; 16]));
        let whole = AuthorityRevisionNotice {
            environment_id,
            revision: AuthorityRevision::new(4),
            reach: RevisionReach::Host,
            evidence_from: 0,
        };
        let CanonicalValue::Map(map) = kr_cbor::to_canonical_value(&whole).expect("encodes") else {
            panic!("a notice is a map");
        };
        assert!(map.get("reach").is_none(), "the whole host is not sent");
        assert!(map.get("evidence_from").is_none());

        let named = AuthorityRevisionNotice {
            reach: reach(3, &[1], &[]),
            ..whole
        };
        let encoded = kr_cbor::to_canonical_value(&named).expect("encodes");
        let decoded: AuthorityRevisionNotice =
            kr_cbor::from_canonical_value(&encoded).expect("decodes");
        assert_eq!(decoded, named);
    }

    /// A reach names the grants and the devices it holds, and a caller that carries neither a grant
    /// nor a device, which cannot be shown to be outside it.
    #[test]
    fn a_reach_names_what_it_holds_and_a_caller_that_carries_neither() {
        let grant = GrantId::new(Uuid::from_bytes([1; 16]));
        let device = DeviceId::new(Uuid::from_bytes([2; 16]));
        let named = reach(0, &[1], &[]);
        assert!(named.names(None, None));
        assert!(named.names(Some(grant), None));
        assert!(!named.names(Some(GrantId::new(Uuid::from_bytes([3; 16]))), Some(device)));
        assert!(RevisionReach::Host.names(Some(grant), Some(device)));
    }

    /// A worker applies a reach only when it has fenced every revision up to its `since`.
    #[test]
    fn a_worker_applies_a_reach_only_from_a_revision_it_has_fenced() {
        let revision = AuthorityRevision::new(6);
        let at = |held: Option<u64>, since: u64| {
            let named = reach(since, &[1], &[]);
            named.applied_by_a_worker_at(held.map(AuthorityRevision::new), revision) == &named
        };
        assert!(at(Some(5), 5), "the one before");
        assert!(
            at(Some(5), 3),
            "a reach that reaches back past what it holds"
        );
        assert!(!at(Some(4), 5), "a revision it missed");
        assert!(!at(None, 0), "a worker that has acknowledged none");
        assert!(
            !at(Some(9), 6),
            "a reach that describes no revision after its own"
        );
        assert!(
            RevisionReach::Host
                .applied_by_a_worker_at(Some(AuthorityRevision::new(5)), revision)
                .is_host()
        );
    }

    /// The reaches of two refused announcements join when the later one describes everything after
    /// the earlier one, and are the whole host's when a revision between them is described by
    /// neither.
    #[test]
    fn the_reaches_of_refused_announcements_join_or_become_the_whole_host() {
        let first = reach(2, &[1], &[]);
        let ends_at = AuthorityRevision::new(3);
        assert_eq!(
            first.then(ends_at, &reach(3, &[2], &[9])),
            reach(2, &[1, 2], &[9])
        );
        assert_eq!(
            first.then(ends_at, &reach(1, &[2], &[])),
            reach(1, &[1, 2], &[]),
            "a later reach that reaches further back joins at the earlier since"
        );
        assert!(
            first.then(ends_at, &reach(4, &[2], &[])).is_host(),
            "revision 4 is described by neither"
        );
        assert!(first.then(ends_at, &RevisionReach::Host).is_host());
        assert!(RevisionReach::Host.then(ends_at, &first).is_host());
    }

    #[test]
    fn a_different_nonce_produces_a_different_transcript() {
        let first = verify_elements(
            SessionId::new(Uuid::NIL),
            SessionEpoch::V1,
            &boot(),
            &start(),
            crate::hello::PROTOCOL_VERSION,
            "/run/w1.sock",
            &Nonce256::from_bytes([1; 32]),
        )
        .expect("encodes");
        let second = verify_elements(
            SessionId::new(Uuid::NIL),
            SessionEpoch::V1,
            &boot(),
            &start(),
            crate::hello::PROTOCOL_VERSION,
            "/run/w1.sock",
            &Nonce256::from_bytes([2; 32]),
        )
        .expect("encodes");
        assert_ne!(first, second);
    }
}
