//! The bridge endpoint, the bootstrap values and the handshake of `kr-shell-bridge/2` (PowerShell:
//! `kr-shell-bridge/1`).
//!
//! The worker listens on one endpoint per session inside its owner-only runtime directory, and
//! tells the shell where it is through two reserved bootstrap variables. Nothing about that
//! endpoint is discoverable: the directory keeps other users out, peer credentials keep other users
//! off the socket, and the proof over the bootstrap secret keeps a process of the same user that
//! merely guessed the path from registering as the root integration.
//!
//! # Frames
//!
//! The bridge carries the same framing as every other local endpoint: a four-byte unsigned
//! big-endian length followed by one KR-CBOR-1 object, bounded by the control stream's maximum
//! frame. [`BRIDGE_STREAM_KIND`] names that bound, and `frame_codec` is the codec both sides use,
//! so the bytes a shell package writes are the bytes the worker's own codec reads.
//!
//! # What a child shell inherits
//!
//! Neither an active root token nor automatic activation, and two independent rules keep it that
//! way:
//!
//! * The bootstrap variables leave the exported environment as soon as the handshake succeeds, so a
//!   child process started afterwards sees no endpoint and no secret. `decide_activation` is the
//!   check a starting shell makes, and with nothing exported it skips activation entirely.
//! * Even with the variables in hand, the handshake binds to the root process the worker started,
//!   and it binds it to the *kernel's* view of the connection rather than to what the hello says. A
//!   child that names its parent's identifier is refused with
//!   [`QualificationReason::ProcessMismatch`], because the process on the other end of the endpoint
//!   is not the one the worker launched.

use kr_cbor::CborError;
use kr_protocol::error::{ErrorCode, ProtocolError};
#[cfg(any(test, feature = "testing"))]
use kr_protocol::frame::FrameCodec;
use kr_protocol::frame::StreamKind;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{RequestId, SessionId};
use kr_protocol::root::{
    DETACH_HINT, FENCE_EXCHANGE_TIMEOUT, FencePublication, RootCommandAcceptedResult,
    RootEditorEnterResult, RootEditorLeaveResult, RootEofDetachResult,
};
use kr_protocol::scalars::{Bytes, DurationMs};
use serde::{Deserialize, Serialize};

use crate::contract::events::{BridgeEvent, EofGesture, LoadedModule, ModuleImports};
use crate::contract::qualification::{BridgeAbi, QualificationReason, ShellKind, qualify};
use crate::contract::requests::{
    BridgeAnswer, LaunchRejectionReason, LaunchTransactionId, WorkerRequest,
};

/// The first bridge protocol.
///
/// A bridge that speaks it sends only the refusal reasons that the list held when the protocol
/// began. The proof over the bootstrap secret is taken over a transcript that names this protocol
/// in every version of the protocol, so a proof does not change with the version a hello offers.
pub const BRIDGE_PROTOCOL_FIRST: &str = "kr-shell-bridge/1";

/// The bridge protocol of a reader that can refuse a launch for a table of its own shell.
///
/// Such a bridge sends refusal reasons that a worker of the first protocol cannot read, and that
/// worker closes the link when one arrives. Offering a protocol that worker does not speak makes
/// it refuse the bridge at the start, in the way it already refuses a bridge of another protocol,
/// so that a package of this protocol and a worker of the first protocol never run side by side.
pub const BRIDGE_PROTOCOL: &str = "kr-shell-bridge/2";

/// The reserved variable that names the bridge endpoint.
///
/// The worker sets it when it launches the root shell and the integration removes it from the
/// exported environment after the handshake.
pub const ENDPOINT_VARIABLE: &str = "KR_SHELL_BRIDGE";

/// The reserved variable that carries the one-time bootstrap secret.
///
/// Unpadded base64url of `BOOTSTRAP_SECRET_LEN` random bytes. It is removed from the exported
/// environment with the endpoint once the handshake is accepted, and the bridge wipes its own
/// decoded copy at the same moment.
pub const SECRET_VARIABLE: &str = "KR_SHELL_BRIDGE_SECRET";

/// Both bootstrap variables, in the order a package reads them.
pub const BOOTSTRAP_VARIABLES: &[&str] = &[ENDPOINT_VARIABLE, SECRET_VARIABLE];

/// The length of the bootstrap secret in bytes.
#[cfg(any(test, feature = "testing"))]
pub const BOOTSTRAP_SECRET_LEN: usize = 32;

/// The length of the proof over the bootstrap secret in bytes.
pub const BOOTSTRAP_PROOF_LEN: usize = 32;

/// The basename of the endpoint inside the session's runtime directory.
pub const ENDPOINT_BASENAME: &str = "shell-bridge";

/// The prefix every Windows named pipe carries.
pub const WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\";

/// The longest endpoint path the contract accepts.
///
/// A Unix socket address is copied into a fixed array, 104 bytes on macOS and 108 on Linux, one of
/// which is the terminator. The tightest platform decides the contract, so a path that validates
/// here binds everywhere rather than on the machine it was written on.
pub const MAX_ENDPOINT_PATH_LEN: usize = 103;

/// The permission bits the endpoint's directory carries.
pub const ENDPOINT_DIRECTORY_MODE: u32 = 0o700;

/// The permission bits the endpoint itself carries.
pub const ENDPOINT_FILE_MODE: u32 = 0o600;

/// The stream kind whose bound the bridge's frames are held to.
pub const BRIDGE_STREAM_KIND: StreamKind = StreamKind::Control;

/// Returns the frame codec both sides of the bridge use.
#[must_use]
#[cfg(any(test, feature = "testing"))]
pub const fn frame_codec() -> FrameCodec {
    FrameCodec::new(BRIDGE_STREAM_KIND)
}

/// Which kind of endpoint the worker is listening on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    /// A Unix domain socket in the session's owner-only runtime directory.
    UnixSocket,
    /// A Windows named pipe whose security descriptor admits the owning user alone.
    WindowsNamedPipe,
}

impl EndpointKind {
    /// Returns the stable wire string.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnixSocket => "unix_socket",
            Self::WindowsNamedPipe => "windows_named_pipe",
        }
    }
}

/// Why an endpoint path cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EndpointFault {
    /// The path is empty.
    #[error("the bridge endpoint path is empty")]
    Empty,
    /// The path is longer than the tightest platform's address family accepts.
    #[error(
        "the bridge endpoint path is {len} bytes, more than the {limit} a socket address holds"
    )]
    TooLong {
        /// The path's length in bytes.
        len: usize,
        /// The bound.
        limit: usize,
    },
    /// A Unix socket path must be absolute, so the shell cannot resolve it against a working
    /// directory a startup file changed.
    #[error("the bridge endpoint path is relative")]
    Relative,
    /// A Windows named pipe must carry the pipe prefix.
    #[error("the bridge endpoint is not a named pipe path")]
    NotAPipe,
    /// The path contains a byte no endpoint name may hold.
    #[error("the bridge endpoint path contains a control character or a null byte")]
    IllegalByte,
}

/// Where the worker listens for its root integration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeEndpoint {
    /// Which kind of endpoint this is.
    pub kind: EndpointKind,
    /// The path or pipe name, exactly as the bootstrap variable carries it.
    pub path: String,
}

impl BridgeEndpoint {
    /// Names a Unix socket endpoint.
    #[must_use]
    pub fn unix(path: impl Into<String>) -> Self {
        Self {
            kind: EndpointKind::UnixSocket,
            path: path.into(),
        }
    }

    /// Names a Windows named pipe endpoint.
    #[must_use]
    pub fn windows_pipe(path: impl Into<String>) -> Self {
        Self {
            kind: EndpointKind::WindowsNamedPipe,
            path: path.into(),
        }
    }

    /// Checks the path against what the platform's address family accepts.
    ///
    /// The permissions are not checked here: the worker creates the endpoint inside a directory it
    /// has already verified is owner-only, and a shell package cannot verify that from a string.
    ///
    /// # Errors
    ///
    /// Returns the first [`EndpointFault`] the path has.
    pub fn validate(&self) -> Result<(), EndpointFault> {
        if self.path.is_empty() {
            return Err(EndpointFault::Empty);
        }
        if self.path.len() > MAX_ENDPOINT_PATH_LEN {
            return Err(EndpointFault::TooLong {
                len: self.path.len(),
                limit: MAX_ENDPOINT_PATH_LEN,
            });
        }
        if self.path.chars().any(char::is_control) {
            return Err(EndpointFault::IllegalByte);
        }
        match self.kind {
            EndpointKind::UnixSocket if !self.path.starts_with('/') => Err(EndpointFault::Relative),
            EndpointKind::WindowsNamedPipe if !self.path.starts_with(WINDOWS_PIPE_PREFIX) => {
                Err(EndpointFault::NotAPipe)
            }
            EndpointKind::UnixSocket | EndpointKind::WindowsNamedPipe => Ok(()),
        }
    }
}

/// Where the bootstrap secret is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretLocation {
    /// In the exported environment, where the shell's own startup files can read it and where a
    /// child process would inherit it. This is true only until the handshake succeeds.
    ExportedEnvironment,
    /// Not in the exported environment: only in the integration's own memory, which nothing a
    /// child process inherits and no user's startup file reaches, and which the bridge wipes as
    /// the handshake is accepted.
    PrivateIntegrationState,
}

impl SecretLocation {
    /// Returns the stable wire string.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExportedEnvironment => "exported_environment",
            Self::PrivateIntegrationState => "private_integration_state",
        }
    }
}

/// The bootstrap values a managed shell starts with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    /// Where the worker is listening.
    pub endpoint: BridgeEndpoint,
    /// The one-time secret the proof is taken over.
    pub secret: Bytes,
}

impl Bootstrap {
    /// Returns the variables the worker exports when it launches the root shell.
    #[must_use]
    pub fn exported_variables(&self) -> Vec<(&'static str, String)> {
        vec![
            (ENDPOINT_VARIABLE, self.endpoint.path.clone()),
            (
                SECRET_VARIABLE,
                kr_protocol::scalars::to_base64url(self.secret.as_slice()),
            ),
        ]
    }

    /// Moves the bootstrap values into private integration state.
    ///
    /// Called once, immediately after the handshake is accepted. The returned state names the
    /// variables the integration removes from the exported environment, where a child process and
    /// a user's startup file could read them. The bridges wipe their own copy of the secret at the
    /// same moment, because nothing reads it after the proof.
    #[must_use]
    #[cfg(test)]
    pub fn retain_after_handshake(self) -> RetainedBootstrap {
        RetainedBootstrap {
            endpoint: self.endpoint,
            secret: self.secret,
            secret_location: SecretLocation::PrivateIntegrationState,
            unexported: unexported_variables(),
        }
    }
}

/// The bootstrap values after the handshake, and what left the environment with them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedBootstrap {
    /// Where the worker is listening.
    pub endpoint: BridgeEndpoint,
    /// The secret, now out of the exported environment.
    pub secret: Bytes,
    /// Where the secret is kept.
    pub secret_location: SecretLocation,
    /// The variables that were removed from the exported environment.
    pub unexported: Vec<String>,
}

/// What a starting shell knows when it decides whether to activate the integration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationInputs {
    /// The endpoint the exported environment names, when it names one.
    pub exported_endpoint: Option<String>,
    /// Whether the exported environment carries the bootstrap secret.
    pub exported_secret: bool,
}

/// Why a shell did not activate the integration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// No bridge endpoint is exported, which is every ordinary shell and every child of a managed
    /// root shell.
    NoEndpoint,
    /// An endpoint without a secret, which is what a copied or forged environment looks like.
    NoSecret,
}

impl SkipReason {
    /// Returns the stable wire string.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoEndpoint => "no_endpoint",
            Self::NoSecret => "no_secret",
        }
    }
}

/// Whether a starting shell activates the integration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activation {
    /// Attempt the handshake. Activation still depends on it succeeding.
    Attempt,
    /// Do not attempt it, and load no user-facing hooks.
    Skip(SkipReason),
}

/// Decides whether a starting shell attempts the handshake at all.
///
/// A guarded startup entry runs in every interactive shell of that user, including one the session's
/// own commands start. This is what keeps it inert in all of them: without both bootstrap values in
/// the exported environment there is nothing to attempt, and after the root handshake there are no
/// bootstrap values to inherit.
#[must_use]
#[cfg(any(test, feature = "testing"))]
pub const fn decide_activation(inputs: &ActivationInputs) -> Activation {
    match inputs.exported_endpoint {
        None => Activation::Skip(SkipReason::NoEndpoint),
        Some(_) if !inputs.exported_secret => Activation::Skip(SkipReason::NoSecret),
        Some(_) => Activation::Attempt,
    }
}

/// One published reader patch and the upstream revision it applies to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRevision {
    /// The patch's name in the package.
    pub name: String,
    /// The upstream revision it was rebased onto.
    pub upstream_revision: String,
    /// The patch's own revision.
    pub revision: String,
}

/// One loadable module the shell will search for, with the ABI it was built against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleEntry {
    /// The module's name.
    pub name: String,
    /// Where the shell searches for it.
    pub search_path: String,
    /// The editor ABI revision it was built against.
    pub editor_abi: String,
}

/// What the bridge says it is.
///
/// All of it is recorded with the session, because a managed contract that cannot name the exact
/// binary and patches behind it is not a qualification claim, only a hope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellIdentity {
    /// Which managed shell this is.
    pub kind: ShellKind,
    /// The executable actually launched.
    pub executable: String,
    /// The upstream shell version.
    pub upstream_version: String,
    /// The editor ABI revision the bridge was built against.
    pub editor_abi: String,
    /// The integration version of the package.
    pub integration_version: String,
    /// Every published reader patch in this package.
    pub patches: Vec<PatchRevision>,
    /// The module tree the shell will load, with each module's ABI.
    pub modules: Vec<ModuleEntry>,
}

/// The first frame a bridge sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeHello {
    /// The protocol the bridge offers.
    pub protocol: String,
    /// The session the bridge believes it belongs to, read from the worker's session variable.
    ///
    /// A claim rather than authority: the endpoint already identifies the session, and this is
    /// checked against it so a shell that inherited a stale environment is refused instead of
    /// registering against the wrong session.
    pub session_id: SessionId,
    /// This shell process, with the kernel's record of when it started.
    pub shell_process: ProcessStartIdentity,
    /// What the shell is.
    pub shell: ShellIdentity,
    /// The mechanisms the bridge implements.
    pub abi: BridgeAbi,
    /// The proof over the bootstrap secret.
    pub proof: Bytes,
}

/// The connection's own identity, as the kernel reports it.
///
/// This is what the endpoint's peer credentials and the platform's process query give the worker:
/// who is actually on the other end, rather than who the first frame says is. A hello is checked
/// against this before its declaration is read at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedPeer {
    /// The caller's operating-system user.
    pub uid: u32,
    /// The caller's process and the kernel's record of when it started, where the platform reports
    /// it. `None` means the platform could not say, which is not a basis for registering a root
    /// integration.
    pub process: Option<ProcessStartIdentity>,
}

/// Whether the worker's own verification of the proof succeeded.
///
/// The comparison happens in the worker, which holds the secret and a constant-time comparison; the
/// contract takes its verdict rather than the bytes, so no part of this crate handles key material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofVerdict {
    /// The proof matches the transcript under the bootstrap secret.
    Verified,
    /// It does not.
    Failed,
}

/// What the worker knows before the first frame arrives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerExpectation {
    /// The session this endpoint belongs to.
    pub session_id: SessionId,
    /// The root shell the worker launched.
    pub root_process: ProcessStartIdentity,
    /// The editor ABI revisions this build was qualified against.
    pub supported_editor_abis: Vec<String>,
    /// The integration versions this build supports.
    pub supported_integration_versions: Vec<String>,
    /// What the package this session launched declares about itself.
    ///
    /// `None` for a worker with no package to compare against, which is a test harness rather than
    /// a managed session. Where it is present the hello must describe the same build: the
    /// executable, the upstream version, the published patches and the module tree, not only the
    /// editor ABI and the integration version. Two builds of one shell share both of those and are
    /// still two different readers.
    pub launched_package: Option<PackageDeclaration>,
    /// Whether a root integration is already registered for this session.
    pub already_registered: bool,
    /// The end-of-file gesture configured for this session, which the accept carries back.
    pub gesture: EofGesture,
}

/// What the package a session launched declares about itself.
///
/// It is the identity record the build wrote, as the build wrote it: the paths in it are the ones
/// the build compiled into the bridge, which a package that has been moved still states. The
/// bridge's own hello says the same things from inside the running shell, and the two are compared:
/// a declaration that does not match the package this worker started describes a different reader,
/// whatever else it proved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageDeclaration {
    /// Which managed shell the package is.
    pub kind: ShellKind,
    /// The executable the host launched.
    pub executable: String,
    /// The upstream shell version the package was built from.
    pub upstream_version: String,
    /// The editor ABI revision the package declares.
    pub editor_abi: String,
    /// The integration version the package declares.
    pub integration_version: String,
    /// Every published reader patch in the package.
    pub patches: Vec<PatchRevision>,
    /// The module tree the package installs.
    pub modules: Vec<ModuleEntry>,
}

impl PackageDeclaration {
    /// Returns the first thing a hello's declaration says differently from this package.
    ///
    /// The comparison is over everything a build fixes. The executable settles which binary is
    /// running, the upstream version and the patches settle which reader is inside it, and the
    /// module tree settles what it will load. Two builds of one shell agree on the editor ABI and
    /// the integration version and differ in all of these.
    #[must_use]
    pub fn disagreement(&self, declared: &ShellIdentity) -> Option<String> {
        if declared.kind != self.kind {
            return Some(format!(
                "it says it is {} and the package is {}",
                declared.kind.as_str(),
                self.kind.as_str()
            ));
        }
        if declared.executable != self.executable {
            return Some(format!(
                "it names {} and the package states {}",
                declared.executable, self.executable
            ));
        }
        if declared.upstream_version != self.upstream_version {
            return Some(format!(
                "it says upstream {} and this package is {}",
                declared.upstream_version, self.upstream_version
            ));
        }
        if declared.editor_abi != self.editor_abi {
            return Some(format!(
                "it says editor ABI {} and this package declares {}",
                declared.editor_abi, self.editor_abi
            ));
        }
        if declared.integration_version != self.integration_version {
            return Some(format!(
                "it says integration version {} and this package declares {}",
                declared.integration_version, self.integration_version
            ));
        }
        if declared.patches != self.patches {
            return Some(
                "its reader patches are not the ones this package was built with".to_owned(),
            );
        }
        if declared.modules != self.modules {
            return Some("its module tree is not the one this package installs".to_owned());
        }
        None
    }
}

/// What the worker answers an accepted bridge with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeAccepted {
    /// The protocol both sides will use.
    pub protocol: String,
    /// The session.
    pub session_id: SessionId,
    /// The editor ABI revision the worker accepted.
    pub editor_abi: String,
    /// How long the worker will hold input for a reader transition or a launch.
    pub hold_ms: DurationMs,
    /// The end-of-file gesture in force at acceptance.
    pub gesture: EofGesture,
    /// The hint an unattributable gesture prints, exactly as written.
    pub hint: String,
    /// Where the bridge must keep the bootstrap secret from now on.
    pub secret_location: SecretLocation,
    /// The variables the bridge removes from the exported environment before it returns.
    pub unexport: Vec<String>,
}

/// What the worker answers a bridge it will not register.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeRefused {
    /// Why.
    pub reason: QualificationReason,
    /// The error the session reports, with the reason's own code.
    pub error: ProtocolError,
}

impl BridgeRefused {
    /// Builds a refusal from a reason.
    #[must_use]
    pub fn new(reason: QualificationReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            error: ProtocolError::new(reason.code(), message),
        }
    }

    /// Returns the error code the refusal carries.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.error.code
    }
}

/// The worker's answer to a hello.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandshakeOutcome {
    /// Registered as this session's root integration.
    Accepted(BridgeAccepted),
    /// Not registered, with the named reason.
    Refused(BridgeRefused),
}

impl HandshakeOutcome {
    /// Returns the refusal's reason, or `None` when the bridge was accepted.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn refusal(&self) -> Option<QualificationReason> {
        match self {
            Self::Accepted(_) => None,
            Self::Refused(refused) => Some(refused.reason),
        }
    }
}

/// Decides a handshake.
///
/// The order is identity first, capability second. A bridge that is not this session's root shell is
/// refused before its declaration is read at all, so an unqualified mechanism is never the headline
/// for what is actually a different process.
#[must_use]
pub fn decide_handshake(
    expectation: &WorkerExpectation,
    peer: &ObservedPeer,
    hello: &BridgeHello,
    proof: ProofVerdict,
) -> HandshakeOutcome {
    use QualificationReason as Reason;

    if hello.protocol != BRIDGE_PROTOCOL && hello.protocol != BRIDGE_PROTOCOL_FIRST {
        return refuse(
            Reason::ProtocolMismatch,
            format!(
                "the bridge offered {} and this worker speaks {BRIDGE_PROTOCOL_FIRST} and \
                 {BRIDGE_PROTOCOL}",
                hello.protocol
            ),
        );
    }
    if hello.session_id != expectation.session_id {
        return refuse(
            Reason::SessionMismatch,
            "the bridge named a different session from the one this endpoint belongs to",
        );
    }
    let Some(observed) = peer.process.as_ref() else {
        return refuse(
            Reason::PeerUnidentified,
            "the platform could not identify the process on the other end of the endpoint",
        );
    };
    if !observed.matches(&expectation.root_process) || !hello.shell_process.matches(observed) {
        // The kernel's view decides. A child that inherited the bootstrap values can name its
        // parent's identifier and compute the matching proof; it cannot be its parent.
        return refuse(
            Reason::ProcessMismatch,
            "the connecting process is not the root shell this session started",
        );
    }
    if proof == ProofVerdict::Failed {
        return refuse(
            Reason::ProofMismatch,
            "the proof over the bootstrap secret did not verify",
        );
    }
    if expectation.already_registered {
        return refuse(
            Reason::AlreadyRegistered,
            "this session already has a registered root integration",
        );
    }
    if let Err(reason) = qualify(hello.shell.kind, &hello.abi) {
        return refuse(reason, unqualified_message(reason, hello));
    }
    if !expectation
        .supported_integration_versions
        .contains(&hello.shell.integration_version)
    {
        return refuse(
            Reason::IntegrationVersionUnsupported,
            format!(
                "integration version {} is not one this build supports",
                hello.shell.integration_version
            ),
        );
    }
    if !expectation
        .supported_editor_abis
        .contains(&hello.shell.editor_abi)
    {
        return refuse(
            Reason::EditorAbiUnsupported,
            format!(
                "editor ABI {} is not one this build was qualified against",
                hello.shell.editor_abi
            ),
        );
    }
    if let Some(module) = hello
        .shell
        .modules
        .iter()
        .find(|module| module.editor_abi != hello.shell.editor_abi)
    {
        return refuse(
            Reason::ModuleTreeUnsupported,
            format!(
                "module {} was built against editor ABI {} and this reader is {}",
                module.name, module.editor_abi, hello.shell.editor_abi
            ),
        );
    }
    // Last, and only for a worker that launched a package: the declaration must be *this* build.
    // Everything above says the reader is one this host supports; this says it is the one this
    // session started.
    if let Some(launched) = expectation.launched_package.as_ref()
        && let Some(disagreement) = launched.disagreement(&hello.shell)
    {
        return refuse(
            Reason::PackageMismatch,
            format!("the declaration is not this session's package: {disagreement}"),
        );
    }
    HandshakeOutcome::Accepted(BridgeAccepted {
        protocol: hello.protocol.clone(),
        session_id: expectation.session_id,
        editor_abi: hello.shell.editor_abi.clone(),
        hold_ms: FENCE_EXCHANGE_TIMEOUT,
        gesture: expectation.gesture.clone(),
        hint: DETACH_HINT.to_owned(),
        secret_location: SecretLocation::PrivateIntegrationState,
        unexport: unexported_variables(),
    })
}

/// Judges the modules a shell holds when its hooks go live.
///
/// This is the second half of the module-tree check. [`decide_handshake`] judges the tree the
/// package declares, when the editor is set up, which can be before a startup file has run; a module
/// a startup file loads may not be there
/// yet, so it is judged here, from what the bridge read of the modules the shell holds by then,
/// before the session qualifies. The two take different inputs and share no code: one compares the
/// editor ABI a declaration names, the other takes the bridge's verdict on what a module imports.
///
/// The person has to act on a module that does not fit, so the first one whose import is missing is
/// named, whatever precedes it. Where none is, the first module that could not be read is named:
/// an inspection that is not whole is not a pass.
///
/// # Errors
///
/// Returns the refusal, with reason [`QualificationReason::ModuleTreeUnsupported`], for the first
/// module that does not bind, or failing that the first that was not read.
pub fn decide_activated_modules(
    reader_abi: &str,
    modules: &[LoadedModule],
) -> Result<(), BridgeRefused> {
    let missing = modules.iter().find_map(|module| match &module.imports {
        ModuleImports::Missing(import) => Some((module, import)),
        ModuleImports::Bound | ModuleImports::NotRead(_) => None,
    });
    if let Some((module, import)) = missing {
        return Err(BridgeRefused::new(
            QualificationReason::ModuleTreeUnsupported,
            format!(
                "module {} imports {import}, which neither this reader ({reader_abi}) nor anything else \
                 the shell holds provides",
                module.name
            ),
        ));
    }
    let unread = modules.iter().find_map(|module| match &module.imports {
        ModuleImports::NotRead(why) => Some((module, why)),
        ModuleImports::Bound | ModuleImports::Missing(_) => None,
    });
    if let Some((module, why)) = unread {
        return Err(BridgeRefused::new(
            QualificationReason::ModuleTreeUnsupported,
            format!(
                "module {} could not be checked against this reader ({reader_abi}): {why}",
                module.name
            ),
        ));
    }
    Ok(())
}

/// Returns the bootstrap variables a completed handshake removes from the exported environment.
#[must_use]
pub fn unexported_variables() -> Vec<String> {
    BOOTSTRAP_VARIABLES
        .iter()
        .map(|name| (*name).to_owned())
        .collect()
}

fn refuse(reason: QualificationReason, message: impl Into<String>) -> HandshakeOutcome {
    HandshakeOutcome::Refused(BridgeRefused::new(reason, message))
}

fn unqualified_message(reason: QualificationReason, hello: &BridgeHello) -> String {
    use QualificationReason as Reason;

    match reason {
        Reason::UnqualifiedMailbox => format!(
            "{} cannot carry a fenced request to the reader",
            hello.abi.mailbox.as_str()
        ),
        Reason::MailboxNotForShell => format!(
            "{} is another reader's mailbox; the {} package implements {}",
            hello.abi.mailbox.as_str(),
            hello.shell.kind.as_str(),
            crate::contract::qualification::MailboxMechanism::for_shell(hello.shell.kind).as_str()
        ),
        Reason::KeyBindingPreEof => {
            "the end-of-file decision must come from the reader's own hook, not a key binding"
                .to_owned()
        }
        Reason::PreEofNotForShell => format!(
            "{} is another reader's mechanism; the {} package takes the decision through {}",
            hello.abi.pre_eof.as_str(),
            hello.shell.kind.as_str(),
            crate::contract::qualification::PreEofMechanism::for_shell(hello.shell.kind).as_str()
        ),
        Reason::UnprovableFence => format!(
            "{} cannot prove a delivery fence: {}",
            hello.abi.fence_proof.as_str(),
            hello.abi.fence_proof.shortfall()
        ),
        Reason::NoCancellationPath => {
            "a takeover needs a cancellation that preserves the edit buffer".to_owned()
        }
        Reason::KeyInjectionForbidden => {
            "a launch is installed through the reader's mailbox; writing a private key into the \
             terminal is not a fallback"
                .to_owned()
        }
        _ => reason.as_str().to_owned(),
    }
}

/// The bytes a proof over the bootstrap secret covers.
///
/// `CBOR(["kr-shell-bridge/1", session_id, endpoint, shell_process, integration_version])`, and the
/// proof is HMAC-SHA-256 over it under the bootstrap secret. Binding the endpoint and the shell's
/// own process identity is what stops a proof taken in one session being replayed in another, or by
/// another process of the same user.
///
/// # Errors
///
/// Returns a [`CborError`] only when the transcript cannot be encoded canonically, which would mean
/// one of its fields is malformed rather than a runtime condition.
pub fn bootstrap_transcript(
    session_id: SessionId,
    endpoint: &BridgeEndpoint,
    shell_process: &ProcessStartIdentity,
    integration_version: &str,
) -> Result<Vec<u8>, CborError> {
    kr_cbor::to_canonical_vec(&(
        BRIDGE_PROTOCOL_FIRST,
        session_id,
        &endpoint.path,
        shell_process,
        integration_version,
    ))
}

/// One frame on the bridge endpoint.
///
/// The union is closed and each side refuses the variants its role does not send: a bridge never
/// sends a [`Self::Request`], and a worker never sends a [`Self::Event`]. A frame that does not
/// belong on this endpoint ends the connection rather than being ignored, because a bridge that
/// misunderstands the direction of this contract cannot be trusted with the fence.
///
/// Every exchange is correlated by an identifier the sender allocates on its own side of the
/// connection, so an answer belongs to its question rather than to whatever is currently in flight.
/// Bridge events are answered too: a detach the worker refuses is how the bridge learns to consume
/// the gesture and print the hint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeFrame {
    /// Bridge to worker: the opening frame.
    Hello(BridgeHello),
    /// Worker to bridge: the answer to the opening frame.
    Handshake(HandshakeOutcome),
    /// Bridge to worker: something the reader did.
    Event {
        /// The bridge's own identifier for this event.
        id: RequestId,
        /// What happened.
        event: BridgeEvent,
    },
    /// Worker to bridge: the answer to one event.
    EventResult {
        /// The event being answered.
        id: RequestId,
        /// The answer.
        result: EventOutcome,
    },
    /// Worker to bridge: something the reader thread must decide.
    Request {
        /// The worker's own identifier for this request.
        id: RequestId,
        /// What to decide.
        request: WorkerRequest,
    },
    /// Bridge to worker: the reader thread's answer to one request.
    Answer {
        /// The request being answered.
        id: RequestId,
        /// The answer.
        answer: BridgeAnswer,
    },
    /// Worker to bridge: whether a fence was published, which the bridge cannot infer from having
    /// acknowledged one.
    FencePublished(FencePublication),
    /// Worker to bridge: the launch transaction is over, and nothing may be installed for it.
    ///
    /// The reader is bound by the same 250 ms as the worker, so this is a belt on top of the
    /// reader's own deadline check rather than the only thing stopping a late installation.
    LaunchRevoked {
        /// The transaction.
        transaction: LaunchTransactionId,
        /// Why it ended.
        reason: LaunchRejectionReason,
    },
}

/// What the worker answers one bridge event with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventOutcome {
    /// The answer to `root.editor.enter`.
    EditorEntered(RootEditorEnterResult),
    /// The answer to `root.editor.leave`.
    EditorLeft(RootEditorLeaveResult),
    /// The answer to an accepted `root.eof.detach`.
    Detached(RootEofDetachResult),
    /// The answer to `root.command.accepted`.
    CommandRecorded(RootCommandAcceptedResult),
    /// The answer to `root.command.resolve`: what to run, and the backend established for it.
    CommandResolved(Box<kr_protocol::root::RootCommandResolveResult>),
    /// The answer to `root.command.block`.
    CommandBlockRecorded(kr_protocol::root::RootCommandBlockResult),
    /// The event was received and needs no answer of its own: an idle report, a gesture change or a
    /// consumed gesture.
    Received,
    /// The event was refused, with the error the session reports.
    ///
    /// A refused detach is the one every bridge must handle: the gesture has already been taken
    /// from the reader, so the bridge consumes it and prints the hint, at most once per prompt.
    Refused(ProtocolError),
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::ProcessStartSource;
    use kr_protocol::scalars::Uuid;

    use super::*;
    use crate::contract::qualification::{FenceProofMechanism, LaunchDelivery};

    fn session() -> SessionId {
        SessionId::new(Uuid::from_bytes([0x11; 16]))
    }

    fn root() -> ProcessStartIdentity {
        ProcessStartIdentity::new(4242, ProcessStartSource::MacosProcBsdInfo, 900)
    }

    fn expectation() -> WorkerExpectation {
        WorkerExpectation {
            session_id: session(),
            root_process: root(),
            supported_editor_abis: vec!["zle-5.9".to_owned()],
            supported_integration_versions: vec!["1".to_owned()],
            launched_package: None,
            already_registered: false,
            gesture: EofGesture::default(),
        }
    }

    fn hello() -> BridgeHello {
        BridgeHello {
            protocol: BRIDGE_PROTOCOL.to_owned(),
            session_id: session(),
            shell_process: root(),
            shell: ShellIdentity {
                kind: ShellKind::Zsh,
                executable: "/opt/kalareach/shells/zsh-5.9/bin/zsh".to_owned(),
                upstream_version: "5.9".to_owned(),
                editor_abi: "zle-5.9".to_owned(),
                integration_version: "1".to_owned(),
                patches: vec![PatchRevision {
                    name: "zle-reader-mailbox".to_owned(),
                    upstream_revision: "zsh-5.9".to_owned(),
                    revision: "1".to_owned(),
                }],
                modules: vec![ModuleEntry {
                    name: "zsh/kr-bridge".to_owned(),
                    search_path: "/opt/kalareach/shells/zsh-5.9/lib/zsh/5.9".to_owned(),
                    editor_abi: "zle-5.9".to_owned(),
                }],
            },
            abi: BridgeAbi::qualified(ShellKind::Zsh),
            proof: Bytes::new(vec![7; BOOTSTRAP_PROOF_LEN]),
        }
    }

    #[test]
    fn each_shells_wire_string_is_the_one_it_serialises_as() {
        for kind in ShellKind::ALL {
            let json = serde_json::to_string(kind).expect("a shell kind serialises");
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
        }
    }

    fn peer() -> ObservedPeer {
        ObservedPeer {
            uid: 501,
            process: Some(root()),
        }
    }

    #[test]
    fn a_bridge_of_the_first_protocol_is_accepted_and_answered_in_it() {
        let first = BridgeHello {
            protocol: BRIDGE_PROTOCOL_FIRST.to_owned(),
            ..hello()
        };
        let outcome = decide_handshake(&expectation(), &peer(), &first, ProofVerdict::Verified);
        let HandshakeOutcome::Accepted(accepted) = outcome else {
            panic!("a bridge of the first protocol registers");
        };
        assert_eq!(accepted.protocol, BRIDGE_PROTOCOL_FIRST);
    }

    #[test]
    fn a_qualified_root_shell_is_accepted() {
        let outcome = decide_handshake(&expectation(), &peer(), &hello(), ProofVerdict::Verified);
        let HandshakeOutcome::Accepted(accepted) = outcome else {
            panic!("a qualified root shell registers");
        };
        assert_eq!(accepted.protocol, BRIDGE_PROTOCOL);
        assert_eq!(accepted.hold_ms.get(), 250);
        assert_eq!(
            accepted.secret_location,
            SecretLocation::PrivateIntegrationState
        );
        assert_eq!(
            accepted.unexport,
            vec![
                "KR_SHELL_BRIDGE".to_owned(),
                "KR_SHELL_BRIDGE_SECRET".to_owned()
            ]
        );
        assert_eq!(accepted.hint, DETACH_HINT);
    }

    #[test]
    fn a_child_shell_is_refused_before_its_declaration_is_read() {
        let child_identity =
            ProcessStartIdentity::new(4243, ProcessStartSource::MacosProcBsdInfo, 901);
        let child_peer = ObservedPeer {
            uid: 501,
            process: Some(child_identity.clone()),
        };
        let declares_itself = BridgeHello {
            shell_process: child_identity,
            abi: BridgeAbi {
                fence_proof: FenceProofMechanism::PromptHook,
                ..BridgeAbi::qualified(ShellKind::Zsh)
            },
            ..hello()
        };
        let outcome = decide_handshake(
            &expectation(),
            &child_peer,
            &declares_itself,
            ProofVerdict::Verified,
        );
        assert_eq!(
            outcome.refusal(),
            Some(QualificationReason::ProcessMismatch)
        );
        // A child that names its parent's identity and computes the matching proof is still not its
        // parent: the kernel's view of the connection decides.
        let claims_its_parent = decide_handshake(
            &expectation(),
            &child_peer,
            &hello(),
            ProofVerdict::Verified,
        );
        assert_eq!(
            claims_its_parent.refusal(),
            Some(QualificationReason::ProcessMismatch)
        );
        // A platform that cannot say who is calling is no basis for registering anything.
        let unidentified = decide_handshake(
            &expectation(),
            &ObservedPeer {
                uid: 501,
                process: None,
            },
            &hello(),
            ProofVerdict::Verified,
        );
        assert_eq!(
            unidentified.refusal(),
            Some(QualificationReason::PeerUnidentified)
        );
    }

    fn loaded(name: &str, imports: ModuleImports) -> LoadedModule {
        LoadedModule {
            name: name.to_owned(),
            path: format!("/home/person/modules/{name}.so"),
            imports,
        }
    }

    /// KR-REQ-07.87
    #[test]
    fn modules_that_bind_leave_the_session_free_to_qualify() {
        assert_eq!(decide_activated_modules("zle-5.9", &[]), Ok(()));
        assert_eq!(
            decide_activated_modules(
                "zle-5.9",
                &[
                    loaded("zsh/complete", ModuleImports::Bound),
                    loaded("kr_user", ModuleImports::Bound)
                ]
            ),
            Ok(())
        );
    }

    /// KR-REQ-07.87, KR-REQ-07.88
    #[test]
    fn a_module_that_imports_what_this_reader_lacks_is_a_named_refusal() {
        let refused = decide_activated_modules(
            "zle-5.9",
            &[
                loaded("zsh/complete", ModuleImports::Bound),
                loaded(
                    "kr_user",
                    ModuleImports::Missing("zle_abi_newer_entry".to_owned()),
                ),
            ],
        )
        .expect_err("a module that cannot bind is refused");
        assert_eq!(refused.reason, QualificationReason::ModuleTreeUnsupported);
        assert_eq!(refused.code(), ErrorCode::ShellIntegrationUnsupported);
        assert_eq!(
            refused.error.message,
            "module kr_user imports zle_abi_newer_entry, which neither this reader (zle-5.9) nor \
             anything else the shell holds provides"
        );
    }

    /// An inspection that is not whole is not a pass: a module this could not read is refused, and
    /// by a message that says it could not be checked rather than that it does not fit.
    #[test]
    fn a_module_that_could_not_be_read_is_refused_and_not_passed() {
        let refused = decide_activated_modules(
            "zle-5.9",
            &[loaded(
                "odd",
                ModuleImports::NotRead("its format is not one this reads".to_owned()),
            )],
        )
        .expect_err("a module nothing could check is not qualified");
        assert_eq!(refused.reason, QualificationReason::ModuleTreeUnsupported);
        assert_eq!(
            refused.error.message,
            "module odd could not be checked against this reader (zle-5.9): its format is not one \
             this reads"
        );
    }

    /// A module that does not fit is what the person has to act on, so it is named before one that
    /// could not be read, whichever comes first in the list.
    #[test]
    fn a_missing_import_is_named_before_an_unread_module() {
        let refused = decide_activated_modules(
            "zle-5.9",
            &[
                loaded("odd", ModuleImports::NotRead("unreadable".to_owned())),
                loaded("kr_user", ModuleImports::Missing("zle_x".to_owned())),
            ],
        )
        .expect_err("refused");
        assert!(
            refused
                .error
                .message
                .starts_with("module kr_user imports zle_x")
        );
    }

    #[test]
    fn a_child_shell_has_nothing_to_activate_from() {
        assert_eq!(
            decide_activation(&ActivationInputs {
                exported_endpoint: None,
                exported_secret: false,
            }),
            Activation::Skip(SkipReason::NoEndpoint)
        );
        assert_eq!(
            decide_activation(&ActivationInputs {
                exported_endpoint: Some("/tmp/kalareach/s/shell-bridge".to_owned()),
                exported_secret: false,
            }),
            Activation::Skip(SkipReason::NoSecret)
        );
        assert_eq!(
            decide_activation(&ActivationInputs {
                exported_endpoint: Some("/tmp/kalareach/s/shell-bridge".to_owned()),
                exported_secret: true,
            }),
            Activation::Attempt
        );
    }

    #[test]
    fn the_secret_leaves_the_environment_with_the_endpoint() {
        let bootstrap = Bootstrap {
            endpoint: BridgeEndpoint::unix("/tmp/kalareach/s/shell-bridge"),
            secret: Bytes::new(vec![3; BOOTSTRAP_SECRET_LEN]),
        };
        let exported = bootstrap.exported_variables();
        assert_eq!(exported.len(), 2);
        assert_eq!(exported[0].0, ENDPOINT_VARIABLE);
        assert_eq!(exported[1].0, SECRET_VARIABLE);
        let retained = bootstrap.retain_after_handshake();
        assert_eq!(
            retained.secret_location,
            SecretLocation::PrivateIntegrationState
        );
        assert_eq!(retained.unexported, unexported_variables());
    }

    #[test]
    fn a_key_injecting_bridge_is_refused_rather_than_reduced() {
        let injecting = BridgeHello {
            abi: BridgeAbi {
                launch_delivery: LaunchDelivery::PseudoTerminalKeyInjection,
                ..BridgeAbi::qualified(ShellKind::Zsh)
            },
            ..hello()
        };
        let outcome = decide_handshake(&expectation(), &peer(), &injecting, ProofVerdict::Verified);
        assert_eq!(
            outcome.refusal(),
            Some(QualificationReason::KeyInjectionForbidden)
        );
        let HandshakeOutcome::Refused(refused) = outcome else {
            panic!("refused");
        };
        assert_eq!(refused.code(), ErrorCode::ShellIntegrationUnsupported);
    }

    #[test]
    fn an_endpoint_path_must_fit_the_tightest_platforms_socket_address() {
        assert_eq!(
            BridgeEndpoint::unix("/tmp/kalareach/s/shell-bridge").validate(),
            Ok(())
        );
        assert_eq!(
            BridgeEndpoint::unix("kalareach/s/shell-bridge").validate(),
            Err(EndpointFault::Relative)
        );
        assert_eq!(
            BridgeEndpoint::unix("").validate(),
            Err(EndpointFault::Empty)
        );
        let long = format!("/tmp/{}", "b".repeat(MAX_ENDPOINT_PATH_LEN));
        assert!(matches!(
            BridgeEndpoint::unix(long).validate(),
            Err(EndpointFault::TooLong { .. })
        ));
        assert_eq!(
            BridgeEndpoint::windows_pipe(r"\\.\pipe\kalareach-shell-bridge").validate(),
            Ok(())
        );
        assert_eq!(
            BridgeEndpoint::windows_pipe("kalareach-shell-bridge").validate(),
            Err(EndpointFault::NotAPipe)
        );
    }

    #[test]
    fn the_transcript_binds_the_session_the_endpoint_and_the_process() {
        let endpoint = BridgeEndpoint::unix("/tmp/kalareach/s/shell-bridge");
        let mine = bootstrap_transcript(session(), &endpoint, &root(), "1").expect("encodes");
        let other_session = bootstrap_transcript(
            SessionId::new(Uuid::from_bytes([0x22; 16])),
            &endpoint,
            &root(),
            "1",
        )
        .expect("encodes");
        let other_endpoint = bootstrap_transcript(
            session(),
            &BridgeEndpoint::unix("/tmp/kalareach/t/shell-bridge"),
            &root(),
            "1",
        )
        .expect("encodes");
        let other_process = bootstrap_transcript(
            session(),
            &endpoint,
            &ProcessStartIdentity::new(4243, ProcessStartSource::MacosProcBsdInfo, 901),
            "1",
        )
        .expect("encodes");
        assert_ne!(mine, other_session);
        assert_ne!(mine, other_endpoint);
        assert_ne!(mine, other_process);
    }

    #[test]
    fn the_bridge_frame_round_trips_through_the_canonical_encoding() {
        let frame = BridgeFrame::Hello(hello());
        let bytes = kr_cbor::to_canonical_vec(&frame).expect("encodes");
        let decoded: BridgeFrame =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("decodes");
        assert_eq!(decoded, frame);
    }
}
