//! The processes the broker launched, their credentials and their immutable source frames.
//!
//! Section 11 gives the broker three things nothing else may hold.
//!
//! * **The processes.** A managed backend belongs to an `application_instance_id`. The broker
//!   tracks it by process identity, never by identifier alone, because a process identifier is
//!   reused within milliseconds of the original exiting.
//! * **The credentials.** "Credentials stay in the broker and never appear in component memory."
//!   [`Credential`] has no accessor that returns its bytes: it can authenticate a presented value
//!   and it can be written into an owner-only registration file, and that is all. A type that
//!   could hand its bytes to a caller would make the rule a convention.
//! * **The source frames.** A decoder reads immutable bytes with a generation and a digest. The
//!   generation advances whenever the bound execution owner changes, so a resource offered from an
//!   earlier execution's frame is refused rather than attributed to the current one.

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{ApplicationInstanceId, SourceEventHandle, SourceGeneration};
use kr_protocol::scalars::{Digest256, TimestampMs};

use crate::broker::error::{BrokerError, Result};

/// Maximum bytes one source frame may carry.
///
/// A frame is one upstream message. Anything larger is a stream, and a stream does not become a
/// pending resource.
pub const MAX_SOURCE_FRAME_BYTES: usize = 1024 * 1024;

/// Length in bytes of a launch credential.
pub const CREDENTIAL_BYTES: usize = 32;

/// The alphabet a credential is rendered in.
const HEX: [u8; 16] = *b"0123456789abcdef";

/// A per-launch secret the broker holds.
///
/// It is generated once per launch, written into an owner-only file for the process the launch
/// starts, and used to authenticate that process when it connects.
///
/// What this type guarantees, exactly: there is no accessor that returns the bytes, `Debug`
/// redacts, the value leaves the broker only through [`Credential::write_file`], and
/// the bytes live in the host's own zeroising secret buffer, so the wipe on drop is the one the
/// cryptography crate performs rather than ordinary stores an optimiser may remove.
pub struct Credential {
    secret: kr_crypto::secret::Secret<CREDENTIAL_BYTES>,
}

impl Credential {
    /// Generates a fresh credential.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::LedgerUnavailable`] when the host has no key material, because a
    /// launch that cannot be authenticated is one the broker declines to make.
    pub fn generate() -> Result<Self> {
        let secret = kr_crypto::secret::Secret::random().map_err(|error| {
            BrokerError::ledger(format!("no key material for a launch credential: {error}"))
        })?;
        Ok(Self { secret })
    }

    /// Builds a credential from known bytes.
    ///
    /// This exists for the registration file the broker itself wrote and for tests. It is not a
    /// way to read one back out: the value goes in and nothing comes out.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; CREDENTIAL_BYTES]) -> Self {
        Self {
            secret: kr_crypto::secret::Secret::from_bytes(bytes),
        }
    }

    /// Returns a second holder of the same credential, inside the broker.
    ///
    /// A backend that authenticates its launch before the launch's record exists keeps one, and
    /// the record takes the other; a launch that is given back leaves the backend its own, so a
    /// retry of the same invocation still authenticates. It never leaves the broker.
    #[must_use]
    pub(crate) const fn duplicate(&self) -> Self {
        Self {
            secret: kr_crypto::secret::Secret::from_bytes(*self.secret.expose()),
        }
    }

    /// Writes the credential to a new owner-only file inside an owner-only directory, for the
    /// launched process to read.
    ///
    /// The host's own owner-only publication is what writes it: the contents are complete before
    /// the name exists, and the create refuses to replace a name already there, so a file another
    /// writer planted is never written into and never read as though this host had written it.
    /// The directory is checked first ([`check_private_directory`]), and a platform that cannot
    /// establish that a file holding a secret is closed to other accounts refuses the publication
    /// instead of writing it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnsupportedCapability`] on a platform without verifiable owner-only
    /// files, and [`BrokerError::LedgerUnavailable`] when the directory is not private or the file
    /// cannot be created or written.
    pub fn write_file(&self, path: &std::path::Path) -> Result<()> {
        if !ManagedProcess::publishes_credential_file() {
            return Err(BrokerError::UnsupportedCapability {
                detail: "this platform cannot prove a file is closed to other accounts, so the \
                         launch credential is not published as a file here"
                    .to_owned(),
            });
        }
        let directory = path
            .parent()
            .ok_or_else(|| BrokerError::ledger(format!("{} names no directory", path.display())))?;
        check_private_directory(directory)?;
        let rendered = self.to_registration_bytes();
        // The rendering is a copy of the secret, and it is wiped when it is dropped at the end of
        // this function, because it is the host's own zeroising buffer.
        let written = kr_ipc::paths::create_new_owner_only_file(path, rendered.expose());
        written.map_err(|error| {
            BrokerError::ledger(format!(
                "could not write the credential file {}: {error}",
                path.display()
            ))
        })
    }

    /// Returns true when `other` is this credential, compared in constant time.
    ///
    /// For two holders inside the broker: the value is not read out to be compared.
    #[cfg(unix)]
    #[must_use]
    pub(crate) fn is_same_as(&self, other: &Self) -> bool {
        kr_crypto::constant_time_eq(self.secret.expose(), other.secret.expose())
    }

    /// Returns true when the presented value is this credential.
    ///
    /// The comparison is the host's own constant-time one, so how much of a wrong value was right
    /// is not something a caller can measure.
    #[must_use]
    pub fn authenticates(&self, presented: &[u8]) -> bool {
        presented.len() == CREDENTIAL_BYTES
            && kr_crypto::constant_time_eq(self.secret.expose(), presented)
    }

    /// Renders the credential for the registration file the launched process reads.
    ///
    /// Private on purpose: the value leaves the broker through the registration file and nowhere
    /// else. It never goes into an argument vector, an environment variable, a URL or a
    /// diagnostic. The rendering is bytes rather than a `String` so the caller can overwrite it.
    fn to_registration_bytes(&self) -> kr_crypto::secret::SecretVec {
        let mut rendered = Vec::with_capacity(CREDENTIAL_BYTES * 2);
        for byte in self.secret.expose() {
            rendered.push(HEX[usize::from(byte >> 4)]);
            rendered.push(HEX[usize::from(byte & 0x0f)]);
        }
        kr_crypto::secret::SecretVec::new(rendered)
    }

    /// Reads a credential back from its registration text.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the text is not exactly the right length of
    /// hexadecimal.
    pub fn from_registration_text(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.len() != CREDENTIAL_BYTES * 2 {
            return Err(BrokerError::invalid(
                "a launch credential is 64 hexadecimal characters",
            ));
        }
        let mut bytes = [0_u8; CREDENTIAL_BYTES];
        for (index, slot) in bytes.iter_mut().enumerate() {
            let pair = text
                .get(index * 2..index * 2 + 2)
                .ok_or_else(|| BrokerError::invalid("a launch credential is hexadecimal"))?;
            *slot = u8::from_str_radix(pair, 16)
                .map_err(|_| BrokerError::invalid("a launch credential is hexadecimal"))?;
        }
        Ok(Self::from_bytes(bytes))
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Credential(<redacted>)")
    }
}

/// How the broker reaches one upstream.
///
/// Section 11 lists the supported transports and then fixes the rule that matters: "Transport
/// handles bind the selected executable, launch, upstream identity and environment; a plugin
/// cannot replace them with an arbitrary URL, process or filesystem path."
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BrokerTransport {
    /// Newline-delimited JSON over the process's own standard input and output.
    StdioJsonLines,
    /// A private Unix socket or Windows named pipe.
    PrivateSocket,
    /// Loopback HTTP.
    LoopbackHttp,
    /// A WebSocket over loopback.
    LoopbackWebSocket,
    /// Server-sent events over loopback.
    LoopbackServerSentEvents,
    /// A bounded byte stream for a custom framing.
    BoundedByteStream,
    /// An explicitly granted transcript tail.
    TranscriptTail,
}

impl BrokerTransport {
    /// Every transport, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::StdioJsonLines,
        Self::PrivateSocket,
        Self::LoopbackHttp,
        Self::LoopbackWebSocket,
        Self::LoopbackServerSentEvents,
        Self::BoundedByteStream,
        Self::TranscriptTail,
    ];

    /// Returns the stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StdioJsonLines => "stdio_json_lines",
            Self::PrivateSocket => "private_socket",
            Self::LoopbackHttp => "loopback_http",
            Self::LoopbackWebSocket => "loopback_websocket",
            Self::LoopbackServerSentEvents => "loopback_server_sent_events",
            Self::BoundedByteStream => "bounded_byte_stream",
            Self::TranscriptTail => "transcript_tail",
        }
    }

    /// Returns true when this transport can carry the qualified opaque forwarding path.
    ///
    /// A transcript tail cannot: it is read-only content, and forwarding needs a channel the host
    /// can write an answer back on.
    #[must_use]
    pub const fn carries_forwarding(self) -> bool {
        !matches!(self, Self::TranscriptTail)
    }
}

impl std::fmt::Display for BrokerTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A transport handle, bound to the launch it belongs to.
///
/// The three bindings are the whole point. A component that asked for "the connection" would be
/// asking for a channel it could then point anywhere; what it gets is a handle that already names
/// the executable, the process and the environment it reaches, and a handle is not something a
/// component can construct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportHandle {
    /// Which transport it is.
    pub transport: BrokerTransport,
    /// The application instance it reaches.
    pub application_instance_id: ApplicationInstanceId,
    /// The executable the launch resolved, by its digest.
    pub executable_digest: Digest256,
    /// The process the launch started.
    pub process: ProcessStartIdentity,
}

/// One process a launch started, which the broker registered and owns.
#[derive(Debug)]
pub struct ManagedProcess {
    /// The instance the process is.
    pub application_instance_id: ApplicationInstanceId,
    /// Its process identity, checked in full on every ownership decision.
    pub process: ProcessStartIdentity,
    /// The handle the broker reaches it through.
    pub handle: TransportHandle,
    /// The credential the process authenticates with. It stays here.
    credential: Credential,
    /// When the broker registered it.
    pub started_at: TimestampMs,
}

impl ManagedProcess {
    /// Records a process a launch started.
    #[must_use]
    pub const fn new(
        application_instance_id: ApplicationInstanceId,
        process: ProcessStartIdentity,
        handle: TransportHandle,
        credential: Credential,
        started_at: TimestampMs,
    ) -> Self {
        Self {
            application_instance_id,
            process,
            handle,
            credential,
            started_at,
        }
    }

    /// Returns true when the presented credential and process identity are this process's.
    ///
    /// Both are required. Section 11: authenticate "against the expected launch/process binding
    /// and private exchange, not an environment-variable session ID alone".
    #[must_use]
    pub fn authenticates(&self, presented: &[u8], process: &ProcessStartIdentity) -> bool {
        self.credential.authenticates(presented) && self.process.matches(process)
    }

    /// Returns true when `exchange` is this launch's private exchange and `process` is the process
    /// the launch started: the two halves of [`ManagedProcess::authenticates`], for a holder of the
    /// launch's credential that is inside the broker.
    #[cfg(unix)]
    #[must_use]
    pub(crate) fn authenticates_launch(
        &self,
        exchange: &Credential,
        process: &ProcessStartIdentity,
    ) -> bool {
        self.credential.is_same_as(exchange) && self.process.matches(process)
    }

    /// Returns true when the presented credential is this launch's private exchange.
    ///
    /// This is the private exchange alone, for a bridge the launched application started: its
    /// process is not this one, and the caller has already bound it to this one by the kernel's
    /// parent chain. Section 11 still wants both halves, and the caller checks the other.
    #[must_use]
    pub fn authenticates_exchange(&self, presented: &[u8]) -> bool {
        self.credential.authenticates(presented)
    }

    /// Returns true when this platform publishes the launch credential as a file.
    ///
    /// Unix and Windows do. On Unix the host reads back the owning user and the mode bits of the
    /// directory it writes into; on Windows it reads the directory's access-control list from an
    /// opened handle and refuses a list that names an account the host does not trust, so on both
    /// "no other account can read this" is a fact rather than a hope. A platform that can do
    /// neither is refused before anything starts.
    #[must_use]
    pub const fn publishes_credential_file() -> bool {
        cfg!(any(unix, windows))
    }

    /// Returns why this platform's command backends do not run, or nothing where they do: an
    /// integrated invocation is given a backend before it starts, and its launcher reaches it.
    ///
    /// It is a fact about the platform apart from [`Self::publishes_credential_file`]: a platform
    /// can prove a file closed to other accounts and still have no launcher that reaches a backend.
    /// Unix runs them. Windows runs them where the kernel's record of when a process started can be
    /// believed on this machine, which is what places a launcher and its program against the
    /// backend: on a machine whose record cannot be believed no launch is admitted. The reason is
    /// one fixed sentence, which the daemon's doctor can state as its own; what the record did is
    /// in the error of the Windows start clock check, `windows::lineage::start_clock`. The doctor
    /// reads this to say whether an enabled integration can launch here, and why not.
    #[must_use]
    pub fn command_backends_failure() -> Option<&'static str> {
        #[cfg(windows)]
        {
            crate::windows::lineage::start_clock()
                .is_err()
                .then_some(START_RECORD_NOT_BELIEVED)
        }
        #[cfg(not(windows))]
        {
            (!cfg!(unix)).then_some("this platform has no command backend")
        }
    }
}

/// Checks that a directory is the owning user's and closed to everybody else.
///
/// On Unix that is the owning user and the mode bits. On Windows it is the directory's own
/// access-control list, read from the opened directory and not from its name: the list must be
/// protected, so nothing above it widens it, and must name no account the machine does not already
/// trust. A directory that is itself a link is refused, whatever it points at.
///
/// # Errors
///
/// Returns [`BrokerError::LedgerUnavailable`] when the directory cannot be read, is not a
/// directory, or is open to another account.
pub fn check_private_directory(directory: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        check_private_directory_list(directory)
    }
    #[cfg(not(windows))]
    {
        check_private_directory_mode(directory)
    }
}

/// The Windows check of [`check_private_directory`].
#[cfg(windows)]
fn check_private_directory_list(directory: &std::path::Path) -> Result<()> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::AsHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let unreadable = |error: std::io::Error| {
        BrokerError::ledger(format!(
            "could not read the registration directory {}: {error}",
            directory.display()
        ))
    };
    // A directory has no data to read, and Windows will not open one without the backup semantics
    // that say so. A link is opened as the link itself and refused by its attributes below, so what
    // the list is read from is the directory that was named and not whatever it points at.
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(directory)
        .map_err(unreadable)?;
    let attributes = opened.metadata().map_err(unreadable)?.file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(BrokerError::ledger(format!(
            "{} is a link, so it is not the directory it names",
            directory.display()
        )));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(BrokerError::ledger(format!(
            "{} is not a directory",
            directory.display()
        )));
    }
    kr_ipc::paths::check_access_list(opened.as_handle(), &directory.display().to_string(), true)
        .map_err(|refusal| match refusal {
            kr_ipc::paths::AccessListRefusal::Policy(detail)
            | kr_ipc::paths::AccessListRefusal::Unreadable(detail) => BrokerError::ledger(format!(
                "{} is not owner-only: {detail}",
                directory.display()
            )),
        })
}

/// Refuses a runtime directory whose ancestors another account could replace.
///
/// Every directory above `directory`, up to the volume's root, is opened as itself and must be no
/// link or junction, and its list must not let an account this host does not trust delete it or what
/// it holds, write its list or take it over. A bind by path resolves each of them, so a directory
/// above the private one that another account can swap would put the socket somewhere this check
/// never read. A directory's own entries for other accounts to read and pass through are fine: a
/// profile's folders and `C:\Users` carry them.
///
/// # Errors
///
/// Returns [`BrokerError::LedgerUnavailable`] when a directory above cannot be read, is a link, or
/// lets another account replace it.
#[cfg(windows)]
pub fn check_the_directories_above(directory: &std::path::Path) -> Result<()> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::AsHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    for above in directory
        .ancestors()
        .skip(1)
        .filter(|above| !above.as_os_str().is_empty())
    {
        let unreadable = |error: std::io::Error| {
            BrokerError::ledger(format!(
                "could not read {}, which lies above the runtime directory {}: {error}",
                above.display(),
                directory.display()
            ))
        };
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(above)
            .map_err(unreadable)?;
        let attributes = opened.metadata().map_err(unreadable)?.file_attributes();
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(BrokerError::ledger(format!(
                "{} lies above the runtime directory {} and is a link, so what is below it can be \
                 moved elsewhere",
                above.display(),
                directory.display()
            )));
        }
        kr_ipc::paths::check_ancestor_access_list(opened.as_handle(), &above.display().to_string())
            .map_err(|refusal| match refusal {
                kr_ipc::paths::AccessListRefusal::Policy(detail)
                | kr_ipc::paths::AccessListRefusal::Unreadable(detail) => {
                    BrokerError::ledger(format!(
                        "{} lies above the runtime directory {} and is not safe to bind below: \
                         {detail}",
                        above.display(),
                        directory.display()
                    ))
                }
            })?;
    }
    Ok(())
}

/// The check of [`check_private_directory`] where the platform has owners and mode bits.
#[cfg(not(windows))]
fn check_private_directory_mode(directory: &std::path::Path) -> Result<()> {
    let metadata = std::fs::metadata(directory).map_err(|error| {
        BrokerError::ledger(format!(
            "could not read the registration directory {}: {error}",
            directory.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(BrokerError::ledger(format!(
            "{} is not a directory",
            directory.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        let mode = metadata.permissions().mode() & 0o777;
        if metadata.uid() != kr_ipc::paths::current_uid() || mode & 0o077 != 0 {
            return Err(BrokerError::ledger(format!(
                "{} is not owner-only (uid {}, mode {mode:o})",
                directory.display(),
                metadata.uid()
            )));
        }
    }
    Ok(())
}

/// One immutable frame of upstream bytes.
///
/// The bytes are shared rather than copied per reader, and nothing that reads them can change
/// them: a decoder is given a handle and a slice, and two decoders reading the same frame read the
/// same bytes.
#[derive(Clone, Debug)]
pub struct SourceFrame {
    /// The handle a decoder names when it offers a resource from this frame.
    pub handle: SourceEventHandle,
    /// The generation this frame belongs to.
    pub generation: SourceGeneration,
    /// The digest of the bytes, so the original is identifiable after the frame has gone.
    pub digest: Digest256,
    /// The bytes themselves.
    bytes: std::sync::Arc<[u8]>,
    /// When the broker received them.
    pub received_at: TimestampMs,
}

impl SourceFrame {
    /// Records one frame of upstream bytes.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the frame is larger than one message may be.
    pub fn new(
        handle: SourceEventHandle,
        generation: SourceGeneration,
        bytes: &[u8],
        received_at: TimestampMs,
    ) -> Result<Self> {
        if bytes.len() > MAX_SOURCE_FRAME_BYTES {
            return Err(BrokerError::invalid(format!(
                "a source frame is at most {MAX_SOURCE_FRAME_BYTES} bytes and this one is {}",
                bytes.len()
            )));
        }
        Ok(Self {
            handle,
            generation,
            digest: Digest256::from_bytes(kr_cbor::sha256(bytes)),
            bytes: bytes.into(),
            received_at,
        })
    }

    /// Returns the frame's bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the frame's bytes as they are shared, so that whoever reads them holds the frame's
    /// own copy and not another.
    #[must_use]
    pub fn shared(&self) -> std::sync::Arc<[u8]> {
        std::sync::Arc::clone(&self.bytes)
    }
}

/// Why a Windows machine runs no command backend: the kernel's record of when a process started is
/// what places a launcher and its program, and it cannot be believed here.
#[cfg(windows)]
const START_RECORD_NOT_BELIEVED: &str =
    "the kernel's record of when a process started cannot be believed on this machine";

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::identity::ProcessStartSource;
    use kr_protocol::scalars::Uuid;

    fn process(pid: u64, start: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(pid, ProcessStartSource::MacosProcBsdInfo, start)
    }

    fn managed(credential: Credential) -> ManagedProcess {
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
        ManagedProcess::new(
            instance,
            process(41, 900),
            TransportHandle {
                transport: BrokerTransport::PrivateSocket,
                application_instance_id: instance,
                executable_digest: Digest256::from_bytes([3; 32]),
                process: process(41, 900),
            },
            credential,
            TimestampMs::new(1),
        )
    }

    #[test]
    fn unix_and_windows_run_command_backends_and_publish_a_credential_file() {
        assert!(ManagedProcess::command_backends_failure().is_none());
        assert!(ManagedProcess::publishes_credential_file());
    }

    #[test]
    fn a_credential_never_prints_itself() {
        let credential = Credential::from_bytes([9; CREDENTIAL_BYTES]);
        assert_eq!(format!("{credential:?}"), "Credential(<redacted>)");
    }

    #[test]
    fn a_registration_round_trip_is_the_only_way_a_credential_moves() {
        let credential = Credential::from_bytes([9; CREDENTIAL_BYTES]);
        let rendered = credential.to_registration_bytes();
        let text = std::str::from_utf8(rendered.expose()).expect("the rendering is ASCII");
        let read = Credential::from_registration_text(text).expect("the text is well formed");
        assert!(read.authenticates(&[9; CREDENTIAL_BYTES]));
        assert!(!read.authenticates(&[8; CREDENTIAL_BYTES]));
        assert!(!read.authenticates(&[9; 16]));
        assert!(Credential::from_registration_text("nonsense").is_err());
    }

    #[test]
    fn a_process_needs_its_credential_and_its_identity() {
        let managed = managed(Credential::from_bytes([9; CREDENTIAL_BYTES]));
        assert!(managed.authenticates(&[9; CREDENTIAL_BYTES], &process(41, 900)));
        // The right secret from the wrong process: a session identifier that leaked is not a
        // launch binding.
        assert!(!managed.authenticates(&[9; CREDENTIAL_BYTES], &process(42, 900)));
        // The same identifier, a different start time: a recycled process identifier.
        assert!(!managed.authenticates(&[9; CREDENTIAL_BYTES], &process(41, 901)));
        // The right process with the wrong secret.
        assert!(!managed.authenticates(&[8; CREDENTIAL_BYTES], &process(41, 900)));
    }

    // Unix only: a credential file is written only where its protection can be proved, which is
    // an owner-only directory; the case below is the other platforms'.
    #[cfg(unix)]
    #[test]
    fn a_registration_file_is_owner_only_and_never_overwrites() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = std::env::temp_dir().join(format!("kr-broker-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("the directory is created");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
            .expect("the directory is made private");
        let path = directory.join("registration");
        let credential = Credential::from_bytes([9; CREDENTIAL_BYTES]);
        credential
            .write_file(&path)
            .expect("the registration is written");
        let mode = std::fs::metadata(&path)
            .expect("the file is there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            credential.write_file(&path).is_err(),
            "a registration file another writer planted is never written into"
        );
        let open = std::env::temp_dir().join(format!("kr-broker-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&open).expect("the directory is created");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755))
            .expect("the directory is made readable by others");
        assert!(
            credential.write_file(&open.join("registration")).is_err(),
            "a credential is never written into a directory other users can read"
        );
        let _ = std::fs::remove_dir_all(&open);
        let text = std::fs::read_to_string(&path).expect("the file reads");
        let read = Credential::from_registration_text(&text).expect("the text is well formed");
        assert!(read.authenticates(&[9; CREDENTIAL_BYTES]));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_source_frame_is_immutable_and_bounded() {
        let frame = SourceFrame::new(
            SourceEventHandle::new("frame-1").expect("valid"),
            SourceGeneration::new(1),
            b"{\"method\":\"session/update\"}",
            TimestampMs::new(1),
        )
        .expect("the frame is recorded");
        let copy = frame.clone();
        assert_eq!(frame.bytes(), copy.bytes());
        assert_eq!(frame.digest, copy.digest);

        let oversized = vec![0_u8; MAX_SOURCE_FRAME_BYTES + 1];
        assert!(
            SourceFrame::new(
                SourceEventHandle::new("frame-2").expect("valid"),
                SourceGeneration::new(1),
                &oversized,
                TimestampMs::new(1),
            )
            .is_err()
        );
    }

    /// A credential is written only into a directory the host can show is private: an ordinary
    /// directory takes none, and one the host made takes it as a file it can read back.
    #[test]
    fn a_credential_is_never_written_where_its_protection_cannot_be_proved() {
        assert!(ManagedProcess::publishes_credential_file());
        #[cfg(unix)]
        let root = kr_ipc::testing::PrivateTempDir::create();
        #[cfg(unix)]
        let ordinary = root.path().join("ordinary");
        #[cfg(not(unix))]
        let ordinary = std::env::temp_dir().join(format!("kr-broker-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&ordinary).expect("the directory is created");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            // A restrictive umask would otherwise make both directories owner-only.
            std::fs::set_permissions(&ordinary, std::fs::Permissions::from_mode(0o755))
                .expect("the child permits access by other accounts");
        }
        let credential = Credential::from_bytes([9; CREDENTIAL_BYTES]);
        assert!(
            credential
                .write_file(&ordinary.join("registration"))
                .is_err()
        );
        assert!(!ordinary.join("registration").exists());

        let private = std::env::temp_dir().join(format!("kr-broker-{}", kr_ipc::new_uuid()));
        kr_ipc::paths::create_private_directory(&private).expect("a private directory is made");
        credential
            .write_file(&private.join("registration"))
            .expect("a directory the host made takes it");
        let _ = std::fs::remove_dir_all(&ordinary);
        let _ = std::fs::remove_dir_all(&private);
    }

    #[test]
    fn a_transcript_tail_cannot_carry_forwarding() {
        assert!(!BrokerTransport::TranscriptTail.carries_forwarding());
        for transport in BrokerTransport::ALL {
            if *transport != BrokerTransport::TranscriptTail {
                assert!(transport.carries_forwarding(), "{transport} should forward");
            }
        }
    }
}
