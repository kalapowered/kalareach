//! Runtime and state directories, and the endpoints inside them.
//!
//! Two directories serve different jobs. The **runtime** directory holds what only makes sense
//! while the host is running: the control socket, the rendezvous socket, each worker's private
//! endpoint and the published worker descriptors. The **state** directory holds what must survive
//! a reboot: the controller registry, each worker's journal and its output spool. Both are
//! owner-only, and both are checked rather than assumed on every open.
//!
//! Unix socket addresses are short. The kernel copies the path into a fixed `sun_path` array of
//! 104 bytes on macOS and 108 on Linux, and a longer path fails at bind time with an error that
//! says nothing useful. Endpoint names here are therefore deliberately terse — an eight-character
//! environment prefix and a display number — and [`EnvironmentPaths`] checks the length itself so
//! the failure names the limit.

use std::path::{Path, PathBuf};

use kr_flush::{NameKind, flush_directory};
use kr_protocol::ids::{EnvironmentId, SessionId};
use kr_protocol::scalars::Uuid;
use kr_protocol::session::DisplayNumber;

use crate::error::{IpcError, Result};

/// Environment variable that replaces the default runtime root.
pub const RUNTIME_DIR_VARIABLE: &str = "KR_RUNTIME_DIR";

/// Environment variable that replaces the default state root.
pub const STATE_DIR_VARIABLE: &str = "KR_STATE_DIR";

/// The permission bits every KalaReach directory carries.
pub const OWNER_ONLY_DIRECTORY_MODE: u32 = 0o700;

/// The permission bits every KalaReach file carries.
pub const OWNER_ONLY_FILE_MODE: u32 = 0o600;

/// The longest socket path this platform's address family accepts.
///
/// One byte of `sun_path` is the terminator, so the usable length is one less than the array.
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH_LEN: usize = 103;

/// The longest socket path this platform's address family accepts.
#[cfg(all(unix, not(target_os = "macos")))]
pub const MAX_SOCKET_PATH_LEN: usize = 107;

/// The longest endpoint name this platform accepts.
#[cfg(windows)]
pub const MAX_SOCKET_PATH_LEN: usize = 256;

/// The two directory roots one installation uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPaths {
    runtime_root: PathBuf,
    state_root: PathBuf,
}

impl HostPaths {
    /// Builds the roots from explicit paths.
    ///
    /// A relative root is resolved against the current directory, once, here. Every path an
    /// installation has is derived from these two, and some of them are given to a process that
    /// runs somewhere else: a worker is started in a directory of its own, and a relative root
    /// would mean a different place to it. Resolving them at the top is what keeps one
    /// installation's paths naming the same directories in every process that holds them, and what
    /// lets an endpoint one process signs be the endpoint another compares it with.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::Io`] when a root cannot be resolved: an empty path, or a current
    /// directory the operating system will not report. An installation whose roots cannot be
    /// resolved is refused here rather than handing a relative one to another process.
    pub fn new(runtime_root: impl Into<PathBuf>, state_root: impl Into<PathBuf>) -> Result<Self> {
        Ok(Self {
            runtime_root: resolve_here(runtime_root.into())?,
            state_root: resolve_here(state_root.into())?,
        })
    }

    /// Resolves the roots for the current user.
    ///
    /// `KR_RUNTIME_DIR` and `KR_STATE_DIR` replace the platform defaults outright. They exist so a
    /// test, a container image or a second installation can be given its own tree; nothing else
    /// changes when they are set.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::IdentityUnavailable`] when neither the platform default nor an override
    /// yields a usable directory.
    pub fn discover() -> Result<Self> {
        let runtime_root = match std::env::var_os(RUNTIME_DIR_VARIABLE) {
            Some(value) => PathBuf::from(value),
            None => default_runtime_root()?,
        };
        let state_root = match std::env::var_os(STATE_DIR_VARIABLE) {
            Some(value) => PathBuf::from(value),
            None => default_state_root()?,
        };
        Self::new(runtime_root, state_root)
    }

    /// Resolves the roots a program of this user finds when neither root variable is set: the
    /// installation the person has, not one given a tree of its own.
    ///
    /// # Errors
    ///
    /// As [`Self::discover`].
    pub fn defaults() -> Result<Self> {
        Self::new(default_runtime_root()?, default_state_root()?)
    }

    /// Whether these are the roots of [`Self::defaults`]. Where those cannot be placed, they are
    /// not.
    #[must_use]
    pub fn are_the_defaults(&self) -> bool {
        Self::defaults().is_ok_and(|defaults| defaults == *self)
    }

    /// Returns the runtime root.
    #[must_use]
    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    /// Returns the state root.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// Returns the file that records this installation's environment identity.
    #[must_use]
    pub fn environment_id_file(&self) -> PathBuf {
        self.state_root.join("environment-id")
    }

    /// Returns the directory holding the locks that keep two launches of one saved conversation
    /// apart, across every session of every environment this user runs.
    ///
    /// A saved conversation lives in the application's own store, which belongs to the operating
    /// system user and not to an environment, so the locks sit in the state root they share. It is
    /// not the runtime root: a claim is held for as long as an execution lives, which can be days,
    /// and the system's cleaner of temporary files empties a runtime root that is under a
    /// temporary directory, file by file, whatever holds the lock. The files are empty, and the
    /// `-1` in the name is the form their names take, which workers of different builds that run
    /// side by side must agree on.
    #[must_use]
    pub fn conversation_claims_dir(&self) -> PathBuf {
        self.state_root.join("conversation-claims-1")
    }

    /// Returns the lock file named `file_name` in [`HostPaths::conversation_claims_dir`].
    ///
    /// The name is the caller's: a conversation is named by typed text, so the caller derives a
    /// name that is safe in a path from it.
    #[must_use]
    pub fn conversation_claim_path(&self, file_name: &str) -> PathBuf {
        self.conversation_claims_dir().join(file_name)
    }

    /// Reads this installation's environment identity, allocating one on first use.
    ///
    /// The identity binds one installation and one OS user. It is a random identifier, never a
    /// hardware fingerprint, and it is written once and then only read.
    ///
    /// # Errors
    ///
    /// Returns an error when the state root cannot be created or the file cannot be read or
    /// written.
    pub fn open_environment_id(&self) -> Result<EnvironmentId> {
        create_private_tree(&self.state_root, &self.state_root)?;
        let path = self.environment_id_file();
        // An identity that already exists is read, and nothing else happens. Publishing first and
        // discovering afterwards that the file was there would make reading a perfectly good
        // identity depend on being able to write a new one.
        if let Some(identity) = read_environment_id(&path)? {
            return Ok(identity);
        }
        // Creation must not replace: two first starts racing here would otherwise each publish
        // their own identity and walk away believing different answers, and the per-environment
        // singleton lock cannot undo a split that happened before it existed. Exactly one caller
        // creates the file; every other caller reads what that one wrote.
        let id = EnvironmentId::new(crate::new_uuid());
        // Only the winner's full identity can ever name a usable witness. A crash before
        // publication can leave an inert file, never a witness for a later allocation.
        let witness = allocation_path(&self.state_root, id);
        let (id, witness) =
            match create_new_owner_only_file(&witness, format!("1 {id} allocated\n").as_bytes()) {
                Ok(()) => (id, Some(witness)),
                Err(error) => {
                    // A failed directory flush can leave the first name published. Never
                    // bind that uncertain witness to the identity or remove a collision.
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "automatic setup unavailable: {error}"
                    );
                    (EnvironmentId::new(crate::new_uuid()), None)
                }
            };
        match create_new_owner_only_file(&path, format!("{id}\n").as_bytes()) {
            Ok(()) => {}
            Err(IpcError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                if let Some(witness) = witness {
                    let _ = std::fs::remove_file(witness);
                }
            }
            Err(error) => return Err(error),
        }
        read_environment_id(&path)?.ok_or_else(|| IpcError::IdentityUnavailable {
            what: "environment identity",
            detail: format!(
                "{}: the file vanished after it was published",
                path.display()
            ),
        })
    }

    /// Reads this installation's environment identity, when it has one, without allocating one.
    ///
    /// For a process that serves an environment it did not create, such as the starter the
    /// environment's scheduled task runs: an installation with no identity has nothing for it to
    /// serve, and making one would be making an installation.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists and cannot be read, or does not hold an identity.
    pub fn recorded_environment_id(&self) -> Result<Option<EnvironmentId>> {
        read_environment_id(&self.environment_id_file())
    }

    /// Returns the directories one environment uses.
    #[must_use]
    pub fn environment(&self, environment_id: EnvironmentId) -> EnvironmentPaths {
        let prefix = short_prefix(environment_id);
        EnvironmentPaths {
            environment_id,
            runtime_root: self.runtime_root.clone(),
            state_root: self.state_root.clone(),
            runtime_dir: self.runtime_root.join(&prefix),
            state_dir: self.state_root.join("environments").join(&prefix),
        }
    }
}

/// The allocation witness stays outside the environment's replaceable directory.
#[must_use]
pub fn allocation_path(state_root: &Path, id: EnvironmentId) -> PathBuf {
    state_root.join(format!("environment-new-{id}"))
}

/// The eight hexadecimal characters that name an environment's directories.
///
/// The full identity stays in the registry and in every descriptor. This prefix only has to be
/// short enough for a socket address and distinct enough for a directory name.
#[must_use]
pub fn short_prefix(environment_id: EnvironmentId) -> String {
    let bytes = environment_id.get();
    let bytes = bytes.as_bytes();
    let mut prefix = String::with_capacity(8);
    for byte in &bytes[..4] {
        prefix.push_str(&format!("{byte:02x}"));
    }
    prefix
}

/// Every path one environment uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvironmentPaths {
    environment_id: EnvironmentId,
    runtime_root: PathBuf,
    state_root: PathBuf,
    runtime_dir: PathBuf,
    state_dir: PathBuf,
}

impl EnvironmentPaths {
    /// Returns the environment these paths belong to.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Returns the runtime directory.
    #[must_use]
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    /// Returns the state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Returns the two roots these directories were derived from.
    #[must_use]
    pub fn host_paths(&self) -> HostPaths {
        HostPaths {
            runtime_root: self.runtime_root.clone(),
            state_root: self.state_root.clone(),
        }
    }

    /// Returns the runtime root these directories were derived from.
    ///
    /// A process that is given the roots can derive every environment's directories itself. A
    /// process given one environment's directory cannot, and would build the prefix twice.
    #[must_use]
    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    /// Returns the state root these directories were derived from.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// Creates every directory this environment needs, owner-only.
    ///
    /// # Errors
    ///
    /// Returns an error when a directory cannot be created, or when one already exists with wider
    /// permissions or a different owner.
    pub fn create(&self) -> Result<()> {
        for path in [&self.runtime_dir, &self.descriptors_dir()] {
            create_private_tree(&self.runtime_root, path)?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        refuse_shared_root(
            &self.runtime_root,
            &SHARED_BETWEEN_DISTRIBUTIONS.map(Path::new),
        )?;
        for path in [
            &self.state_dir,
            &self.journals_dir(),
            &self.spool_dir(),
            &self.output_times_dir(),
            &self.jobs_dir(),
            &self.secrets_dir(),
            &self.workers_dir(),
        ] {
            create_private_tree(&self.state_root, path)?;
        }
        // The directory name is an eight-character prefix, short enough for a socket address but
        // not unique. Each directory therefore carries the complete identity, and a second
        // environment whose identity shares that prefix is refused rather than allowed to open
        // another environment's registry, journals and sockets.
        self.claim_identity(&self.runtime_dir)?;
        self.create_state_dir()
    }

    /// Creates this environment's state directory and the identity marker in it, and nothing else:
    /// no runtime directory and none of the state directory's subdirectories.
    ///
    /// For a command that keeps one file of its own in the state directory and has nothing to run.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory cannot be created, when one already exists with wider
    /// permissions or a different owner, or when its identity belongs to another environment.
    pub fn create_state_dir(&self) -> Result<()> {
        create_private_tree(&self.state_root, &self.state_dir)?;
        self.claim_identity(&self.state_dir)
    }

    fn claim_identity(&self, directory: &Path) -> Result<()> {
        let marker = directory.join(ENVIRONMENT_MARKER);
        match std::fs::read_to_string(&marker) {
            Ok(text) => {
                let recorded = text.trim();
                if recorded == self.environment_id.to_string() {
                    Ok(())
                } else {
                    Err(IpcError::EnvironmentPrefixCollision {
                        path: directory.to_path_buf(),
                        holder: recorded.to_owned(),
                        requested: self.environment_id.to_string(),
                    })
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_owner_only_file(&marker, format!("{}\n", self.environment_id).as_bytes())
            }
            Err(error) => Err(IpcError::io("read", marker, error)),
        }
    }

    /// Returns the file that holds this environment's clock floor for the current boot.
    ///
    /// In the runtime directory, beside the endpoints and the descriptors: it is owner-only, it is
    /// on the internal disk, and like them it describes this boot and no other ([`crate::floor`]).
    #[must_use]
    pub fn utc_floor_file(&self) -> PathBuf {
        self.runtime_dir.join("utc-floor")
    }

    /// Returns the directory holding published worker descriptors.
    #[must_use]
    pub fn descriptors_dir(&self) -> PathBuf {
        self.runtime_dir.join("sessions")
    }

    /// Returns the descriptor file of one session.
    #[must_use]
    pub fn descriptor_file(&self, session_id: SessionId) -> PathBuf {
        self.descriptors_dir().join(format!("{session_id}.kr"))
    }

    /// Returns the controller's client endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the path does not fit the platform's socket
    /// address.
    pub fn controller_endpoint(&self) -> Result<Endpoint> {
        self.endpoint("c")
    }

    /// Returns the controller's owner-only rendezvous endpoint.
    ///
    /// Only a worker's startup handshake, and a running worker's request for the plugin runtime, are
    /// accepted there.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the path does not fit the platform's socket
    /// address.
    pub fn rendezvous_endpoint(&self) -> Result<Endpoint> {
        self.endpoint("r")
    }

    /// Returns the controller's attachment-chunk endpoint.
    ///
    /// A 1 MiB chunk does not fit a control frame, so a local client sends a transfer's chunks
    /// here and the controller frames this connection at the attachment bound. It is the local form
    /// of the protocol's attachment-chunk stream: everything else about the connection is the
    /// control endpoint's. The role is one letter because a Unix socket address is short on macOS.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the path does not fit the platform's socket
    /// address.
    pub fn attachment_chunk_endpoint(&self) -> Result<Endpoint> {
        self.endpoint("t")
    }

    /// Returns one worker's private endpoint.
    ///
    /// Display numbers are never reused within an environment, so the name identifies one worker
    /// for the life of the installation. It is still only a hint: a client proves which worker
    /// answers with a fresh challenge.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the path does not fit the platform's socket
    /// address.
    pub fn worker_endpoint(&self, display_number: DisplayNumber) -> Result<Endpoint> {
        self.endpoint(&format!("w{}", display_number.get()))
    }

    /// Returns the controller's singleton lock file.
    #[must_use]
    pub fn singleton_lock(&self) -> PathBuf {
        self.state_dir.join("controller.lock")
    }

    /// Returns the controller registry database.
    #[must_use]
    pub fn registry_database(&self) -> PathBuf {
        self.state_dir.join("registry.sqlite")
    }

    /// Returns the directory holding worker journals.
    #[must_use]
    pub fn journals_dir(&self) -> PathBuf {
        self.state_dir.join("sessions")
    }

    /// Returns one worker's private journal.
    #[must_use]
    pub fn journal_database(&self, session_id: SessionId) -> PathBuf {
        self.journals_dir()
            .join(format!("session-{session_id}.sqlite"))
    }

    /// Returns the directory holding output spools.
    #[must_use]
    pub fn spool_dir(&self) -> PathBuf {
        self.state_dir.join("spool")
    }

    /// Returns one session's output spool.
    #[must_use]
    pub fn session_spool(&self, session_id: SessionId) -> PathBuf {
        self.spool_dir().join(format!("{session_id}.log"))
    }

    /// Returns the directory holding the time indexes of retained output.
    ///
    /// It lies beside the spool and not inside it, so nothing that lists or measures a spool meets
    /// an index, and a release from before the indexes, which reads the spool by its own rules,
    /// never sees one.
    #[must_use]
    pub fn output_times_dir(&self) -> PathBuf {
        self.state_dir.join("output-times")
    }

    /// Returns the index of when one session's retained output was produced.
    #[must_use]
    pub fn session_output_times(&self, session_id: SessionId) -> PathBuf {
        self.output_times_dir().join(format!("{session_id}.sqlite"))
    }

    /// Returns the directory holding the locks that keep two recoveries of one session apart.
    ///
    /// It is in the runtime directory: a lock describes this boot and no other, and the operating
    /// system releases it with the process that holds it.
    #[must_use]
    pub fn recoveries_dir(&self) -> PathBuf {
        self.runtime_dir.join("recoveries")
    }

    /// Returns the lock held while one session's stores are recovered, migrated or collected by a
    /// process that is not the session's worker.
    #[must_use]
    pub fn recovery_lock(&self, session_id: SessionId) -> PathBuf {
        self.recoveries_dir().join(format!("{session_id}.lock"))
    }

    /// Returns the directory holding generated per-session job definitions.
    #[must_use]
    pub fn jobs_dir(&self) -> PathBuf {
        self.state_dir.join("jobs")
    }

    /// Returns the directory holding one directory per worker.
    #[must_use]
    pub fn workers_dir(&self) -> PathBuf {
        self.state_dir.join("workers")
    }

    /// Returns the directory one worker process runs in.
    ///
    /// A worker is started by the platform's service manager rather than by the daemon, so it
    /// inherits nothing worth having: the launcher's directory belongs to whoever ran the
    /// installer, and a service manager's belongs to the system. It is given a directory of its
    /// own instead, inside the environment it belongs to, which it can be relied on to be able to
    /// read and which no user data is under. Holding it open for the life of the session also
    /// keeps the worker from pinning a directory somebody may want to unmount.
    #[must_use]
    pub fn worker_dir(&self, session_id: SessionId) -> PathBuf {
        self.workers_dir().join(session_id.to_string())
    }

    /// Returns the directory the secret-store fallback writes to.
    #[must_use]
    pub fn secrets_dir(&self) -> PathBuf {
        self.state_dir.join("secrets")
    }

    /// Returns the endpoint on which this environment's starter takes a launch from the daemon.
    ///
    /// Windows only: there the environment's scheduled task runs a starter, and the starter, not
    /// the daemon, creates each worker ([`crate::starter`]). One instance of this pipe waits for
    /// each launch the daemon has handed over.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the name does not fit the platform's limit.
    #[cfg(windows)]
    pub fn starter_endpoint(&self) -> Result<Endpoint> {
        self.endpoint("s")
    }

    /// Returns the directory in which a request to start this environment's daemon waits for the
    /// starter that takes it.
    ///
    /// In the runtime directory: a request belongs to one boot, and its deadline is counted on that
    /// boot's clock ([`crate::starter`]).
    #[must_use]
    pub fn start_claims_dir(&self) -> PathBuf {
        self.runtime_dir.join("claims")
    }

    #[cfg(unix)]
    fn endpoint(&self, role: &str) -> Result<Endpoint> {
        Endpoint::from_path(self.runtime_dir.join(format!("{role}.sock")))
    }

    #[cfg(windows)]
    fn endpoint(&self, role: &str) -> Result<Endpoint> {
        // A named pipe lives in the pipe namespace, not the filesystem, so the address is a name
        // rather than a path. It is scoped by the user and the environment for the same reason the
        // Unix socket lives in a per-user, per-environment directory.
        Endpoint::from_name(format!(
            "kalareach-{}-{}-{role}",
            current_uid(),
            short_prefix(self.environment_id)
        ))
    }
}

/// The address of one local endpoint.
///
/// On Unix this is a filesystem path inside the owner-only runtime directory. On Windows it is a
/// named-pipe name; the pipe namespace has no directory permissions to inherit, so the pipe
/// carries an owner-only access-control list instead.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Endpoint(PathBuf);

impl Endpoint {
    /// Wraps a path, checking it against the platform's address limit.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the path is too long to bind.
    pub fn from_path(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        // A descriptor carries this address as text. A path that is not valid UTF-8 would be
        // published in a different form from the one that was bound, so it is refused here rather
        // than quietly altered by a lossy conversion.
        if path.to_str().is_none() {
            return Err(IpcError::io(
                "bind",
                &path,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "an endpoint path must be valid UTF-8",
                ),
            ));
        }
        let len = path.as_os_str().as_encoded_bytes().len();
        if len > MAX_SOCKET_PATH_LEN {
            return Err(IpcError::SocketPathTooLong {
                path,
                len,
                limit: MAX_SOCKET_PATH_LEN,
            });
        }
        Ok(Self(path))
    }

    /// Wraps a namespaced endpoint name.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError::SocketPathTooLong`] when the name is longer than the platform accepts.
    pub fn from_name(name: impl Into<String>) -> Result<Self> {
        Self::from_path(PathBuf::from(name.into()))
    }

    /// Returns the address as a path.
    ///
    /// On Windows this is the pipe name rather than a filesystem path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// Returns the address as text, for a descriptor or a diagnostic.
    ///
    /// The constructor refused a path that is not valid UTF-8, so this is the exact address that
    /// was bound.
    #[must_use]
    pub fn as_text(&self) -> String {
        self.0
            .to_str()
            .expect("an endpoint path was checked for UTF-8 when it was built")
            .to_owned()
    }
}

impl core::fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(&self.as_text())
    }
}

/// Returns `path` against the current directory.
///
/// # Errors
///
/// Returns [`IpcError::Io`] when the path is empty or the current directory cannot be read.
pub fn resolve_here(path: PathBuf) -> Result<PathBuf> {
    std::path::absolute(&path).map_err(|error| IpcError::io("resolve", path, error))
}

/// The file that records which environment owns a directory whose name is only a prefix.
pub const ENVIRONMENT_MARKER: &str = "environment";

/// Creates a KalaReach directory tree with mode 0700, under a root this installation owns.
///
/// Only the root and the directories below it are KalaReach's. Their parents are not: `/tmp` is
/// world-writable by design, and `~/.cache` and `~/.local/state` are ordinarily group-readable.
/// Demanding 0700 of those would refuse to start on a perfectly normal system, so the boundary is
/// explicit: a directory above `root` that exists is checked for nothing and left as it is, and
/// `root` itself and every component below it is created with mode 0700 and verified on every open;
/// on macOS the check also reads the access list, which a new directory takes the inheritable
/// entries of from the one above it. A directory above `root` that is missing is made here, and it
/// is made with mode 0700 like the rest, whatever the process's umask: a parent that one KalaReach
/// program makes is another one's root (the store of releases lies inside the state root on macOS),
/// and a directory made wider than that would be refused on the next open.
///
/// # Errors
///
/// Returns an error when `path` is not inside `root`, when a directory cannot be created, or when
/// one exists with the wrong owner or wider permissions, or as a symbolic link.
pub fn create_private_tree(root: &Path, path: &Path) -> Result<()> {
    let relative = path.strip_prefix(root).map_err(|_| {
        IpcError::io(
            "create",
            path,
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the path is outside this installation's root",
            ),
        )
    })?;
    if let Some(parent) = root.parent()
        && !parent.as_os_str().is_empty()
    {
        create_dir_all_owner_only(parent).map_err(|error| IpcError::io("create", parent, error))?;
    }
    let mut current = root.to_path_buf();
    create_private_directory(&current)?;
    for component in relative.components() {
        current.push(component);
        create_private_directory(&current)?;
    }
    Ok(())
}

/// Creates a directory and the ones above it that are missing, each with mode 0700 on Unix whatever
/// the process's umask, and leaves one that exists as it is: it is not checked, and a symbolic link
/// to a directory is followed.
///
/// This is `std::fs::create_dir_all` with a mode of its own. [`create_private_tree`] uses it for the
/// directories above a root that are missing, which it makes with mode 0700 and does not check. A
/// caller that makes a directory below a root this installation verifies uses it where the root
/// keeps others out and what is left to settle is the mode of what the host makes: a directory that
/// exists there with a wider mode is one an earlier release made with the umask's mode, which
/// [`create_private_tree`] would refuse. A directory made on Windows takes the access list of the
/// one above it, and the check of a root there accepts that list.
///
/// # Errors
///
/// Returns the failure of the operating system when a directory cannot be created.
#[cfg(unix)]
pub fn create_dir_all_owner_only(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(OWNER_ONLY_DIRECTORY_MODE)
        .create(path)
}

/// As on Unix, for a platform whose directories take the access list of the one above them.
///
/// # Errors
///
/// Returns the failure of the operating system when a directory cannot be created.
#[cfg(windows)]
pub fn create_dir_all_owner_only(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Creates one directory owner-only, or checks an existing one.
///
/// A directory that already exists with a different owner, wider permissions, or as a symbolic
/// link is an error rather than something to repair silently: the host cannot tell whether it was
/// widened by accident or by someone else, and both answers make the endpoints inside it
/// untrustworthy.
///
/// # Errors
///
/// Returns an error when the directory cannot be created, or when it exists with the wrong owner
/// or permissions.
pub fn create_private_directory(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(without_final_separator(path)) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(IpcError::io(
                "open",
                path,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "a KalaReach directory must not be a symbolic link",
                ),
            ));
        }
        Ok(metadata) if metadata.is_dir() => return check_owner_only(path, &metadata),
        Ok(_) => {
            return Err(IpcError::io(
                "create",
                path,
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "exists and is not a directory",
                ),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(IpcError::io("inspect", path, error)),
    }
    build_owner_only_directory(path)?;
    let metadata = std::fs::symlink_metadata(without_final_separator(path))
        .map_err(|error| IpcError::io("inspect", path, error))?;
    check_owner_only(path, &metadata)
}

/// `path` without a final separator, to look the name up by.
///
/// The operating system resolves a symbolic link whose name ends in a separator, so the name
/// `link/` is looked up as the directory the link points to, and the link goes unseen. A root given
/// that way has to be looked at as the name it is. Only the lookups drop the separator: the path in an
/// error stays as it was given, so that a caller that shows the configured root finds it.
fn without_final_separator(path: &Path) -> &Path {
    path.components().as_path()
}

/// Creates one owner-only directory that was not there, and says whether it did.
///
/// [`create_private_directory`] takes a directory that is already there once it has checked it. A
/// caller that removes what it made has to know that it made it, and a second caller that picks the
/// same name must not end up holding the first one's directory, so this returns `false` for a name
/// that was taken and leaves what is there alone.
///
/// # Errors
///
/// Returns an error when the directory cannot be created, or when the one created is not
/// owner-only.
#[cfg(feature = "testing")]
pub(crate) fn create_new_private_directory(path: &Path) -> Result<bool> {
    if !build_owner_only_directory(path)? {
        return Ok(false);
    }
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| IpcError::io("inspect", path, error))?;
    check_owner_only(path, &metadata)?;
    Ok(true)
}

/// Creates the directory with owner-only permissions. Returns `false` when something was already
/// at `path`, which is left as it is.
#[cfg(unix)]
fn build_owner_only_directory(path: &Path) -> Result<bool> {
    use std::os::unix::fs::DirBuilderExt as _;

    match std::fs::DirBuilder::new()
        .mode(OWNER_ONLY_DIRECTORY_MODE)
        .create(path)
    {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(IpcError::io("create", path, error)),
    }
}

/// Creates the directory with an access-control list of this host's own.
///
/// The list is protected, so nothing above it in the user profile is inherited into it, and it
/// carries an inherit-only entry for the object's owner, so a file or a directory created beneath
/// it is owner-only without a second call per object. Returns `false` when something was already
/// at `path`, which is left as it is.
#[cfg(windows)]
fn build_owner_only_directory(path: &Path) -> Result<bool> {
    windows::create_owner_only_directory(path)
}

/// Checks that a directory belongs to this user, that its mode grants the group and others nothing,
/// and that its access list lets no other account in.
///
/// The list is asked about only for a directory of this user's own: another user's is refused
/// whatever its list says. A list that lets another account in is refused as such and never as a
/// mode, since a mode does not remove an entry of a list: the command that mends a mode would leave
/// the directory open to that account, and the check would then pass it.
#[cfg(unix)]
fn check_owner_only(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    let expected_uid = current_uid();
    let found_uid = metadata.uid();
    let found_mode = metadata.mode() & 0o777;
    let mode_refused = found_uid != expected_uid || found_mode & 0o077 != 0;
    if found_uid == expected_uid
        && let Some(detail) = others_in_access_list(path)
    {
        return Err(IpcError::DirectoryAccessRefused {
            path: path.to_path_buf(),
            detail: if mode_refused {
                format!("{detail}, and its mode is {found_mode:04o}")
            } else {
                detail
            },
        });
    }
    if mode_refused {
        return Err(IpcError::DirectoryNotOwnerOnly {
            path: path.to_path_buf(),
            expected_uid,
            found_uid,
            found_mode,
        });
    }
    Ok(())
}

/// What the access list of a directory of this user's says about other accounts, when it has an
/// allow entry for one or cannot be read: none when it has no allow entry but this user's.
///
/// An entry that denies, and an entry for this user, give nobody else anything. The rule is
/// conservative: every allow entry for an account that is not known to be this user's refuses the
/// directory, whatever it grants and wherever it stands, so an entry of no permissions, an allow
/// that a deny before it cancels, an entry for a group of one and an entry that only children
/// inherit all refuse it. On macOS the list is separate from the mode and `chmod 700` leaves it as
/// it was. On Linux the mode's group bits are the mask of a list, so `chmod 700` makes its named
/// entries void, and there is nothing to read.
#[cfg(target_os = "macos")]
fn others_in_access_list(path: &Path) -> Option<String> {
    access_list_verdict(exacl::getfacl(path, None), || {
        names_of_this_user(passwd_entry())
    })
}

/// The names an entry of an access list for this user goes by: the short name the system's record
/// gives, unless it is a number or the text of a GUID.
///
/// The list names an account by that short name, a user number the system has no record of by the
/// number itself, and an identity no account has by its GUID's text, with a user's kind in each
/// case. A name of either form is not known to be this user's: an account can be called "424242"
/// while the user number 424242 has no record, and the two are named alike. An entry by such a name
/// is taken for another account's, which refuses a list that names this user by number or GUID; the
/// same holds when there is no record of this user. Two accounts with one short name in different
/// databases of accounts cannot be told apart from what the list gives.
#[cfg(target_os = "macos")]
fn names_of_this_user(record: Option<PasswdEntry>) -> Vec<String> {
    record
        .map(|account| account.name)
        .filter(|name| !name.bytes().all(|byte| byte.is_ascii_digit()))
        .filter(|name| uuid::Uuid::try_parse(name).is_err())
        .into_iter()
        .collect()
}

/// As the platform's list is read for [`others_in_access_list`], with a failure to read it counted
/// against the directory: what cannot be established to be closed is not called closed. `own`
/// gives the names this user's entries go by, and is asked for only when the list allows somebody.
#[cfg(target_os = "macos")]
fn access_list_verdict(
    read: std::io::Result<Vec<exacl::AclEntry>>,
    own: impl FnOnce() -> Vec<String>,
) -> Option<String> {
    match read {
        Ok(entries) => {
            let mut allowing = entries.iter().filter(|entry| entry.allow).peekable();
            allowing.peek()?;
            let own = own();
            allowing
                .any(|entry| {
                    !(entry.kind == exacl::AclEntryKind::User && own.contains(&entry.name))
                })
                .then(|| {
                    "its access list has an allow entry for an account not known to be yours"
                        .to_owned()
                })
        }
        // A file system that does not support access lists has none to let anybody in. The error
        // reaches here from the library with the path in its text and without its code, so it is
        // the kind that says so: the system's "not supported on the file system" is `Unsupported`.
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => None,
        Err(error) => Some(format!("its access list could not be read: {error}")),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn others_in_access_list(_path: &Path) -> Option<String> {
    None
}

/// Checks that a directory belongs to this user and that its list names nobody else.
///
/// Windows has no mode bits, so the question the Unix check asks of a mode is asked of the
/// object's access-control list, and it is read from a handle rather than from the name: what
/// answers is the directory that was opened.
///
/// A *protected* list is not demanded here, though every directory this host creates carries one.
/// A KalaReach root can legitimately be created on the way to another - on Windows the runtime
/// root lives inside the state root - and a directory created as a parent is an ordinary one of
/// the user's profile until this host adopts it. Its inherited entries name this user, the local
/// system and the administrators group, all of which already hold the machine, and demanding
/// protection of it would refuse a perfectly ordinary installation for a reason it could not act
/// on. What is refused is a directory owned by another account, or one whose list grants access to
/// anybody but the accounts above. A directory whose list must be proof against the one above it
/// asks for that explicitly, through [`check_access_list`].
#[cfg(windows)]
fn check_owner_only(path: &Path, _metadata: &std::fs::Metadata) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    // A directory has no data to read, and Windows will not open one at all without the backup
    // semantics that say so. The open asks for read access, which carries the right to read the
    // object's own security information, and for nothing else.
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|error| IpcError::io("inspect", path, error))?;
    let what = path.display().to_string();
    match check_access_list(directory.as_handle(), &what, false) {
        Ok(()) => Ok(()),
        Err(AccessListRefusal::Policy(detail)) => Err(IpcError::DirectoryAccessRefused {
            path: path.to_path_buf(),
            detail,
        }),
        Err(AccessListRefusal::Unreadable(detail)) => {
            Err(IpcError::io("inspect", path, std::io::Error::other(detail)))
        }
    }
}

/// The Windows access rules of this host's own directories.
///
/// Windows has no mode bits, so the equivalent of `0700` is the object's access-control list. Two
/// things have to happen to it. A directory is created with a list of this host's own, protected
/// so nothing is inherited into it from the user profile above. Every later open reads the list
/// back from the handle it just opened and refuses one that has been widened, because a directory
/// that already existed is a directory this host did not create.
///
/// This is one of the three places in this crate that leave safe Rust. The list comes from
/// `advapi32` and is applied by `kernel32`, and reading one back is four more calls into the same
/// library.
#[cfg(windows)]
mod windows {
    #![expect(
        unsafe_code,
        reason = "an owner-only access-control list, and reading one or a file's whole access back \
                  from an opened handle, are calls into advapi32, which has no safe interface"
    )]

    use std::os::windows::io::{AsRawHandle as _, BorrowedHandle};
    use std::path::Path;

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GENERIC_ALL,
        GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE, HANDLE, LocalFree,
    };
    use windows_sys::Win32::Foundation::{
        OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_DELETE_PENDING,
        STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SUCCESS, UNICODE_STRING,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ATTRIBUTE_SECURITY_INFORMATION,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetKernelObjectSecurity, GetLengthSid,
        GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
        GetSecurityDescriptorSacl, GetTokenInformation, INHERIT_ONLY_ACE, INHERITED_ACE,
        IsValidSid, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SCOPE_SECURITY_INFORMATION, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
        SE_SACL_AUTO_INHERITED, SE_SACL_PROTECTED, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
        TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenGroups,
        TokenOwner, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, DELETE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_ENCRYPTED, FILE_DELETE_CHILD,
        FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_FILTER_SECURITY_INFORMATION, PROCESS_TRUST_LABEL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::error::{IpcError, Result};

    /// Opens a name directly inside a directory, from the directory's own open handle.
    ///
    /// This is the [`openat`] of this platform, which has no Win32 call for it. The name is resolved
    /// against the handle in one step, so a directory swapped for another since the handle was
    /// opened is never consulted (its handle still names the directory that was checked), and a file
    /// replaced by a rename while this runs opens as one whole version or the other and never as
    /// nothing. The name carries no separator, so it cannot climb out of the directory. The
    /// reparse-point option opens a link itself rather than following it, so the caller refuses one
    /// by its attributes rather than being sent wherever it points.
    ///
    /// `None` is a name that is not there, or whose removal is pending, which a caller reads as no
    /// descriptor rather than a failure.
    ///
    /// [`openat`]: https://man7.org/linux/man-pages/man2/openat.2.html
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the name cannot be opened for a reason other than
    /// its absence.
    pub fn open_child(
        directory: BorrowedHandle<'_>,
        name: &std::ffi::OsStr,
    ) -> std::io::Result<Option<std::fs::File>> {
        use std::os::windows::ffi::OsStrExt as _;
        use std::os::windows::io::FromRawHandle as _;

        let mut wide: Vec<u16> = name.encode_wide().collect();
        // A name resolved relative to a directory handle is one component, so a separator in it, or
        // the whole-path forms the native call would otherwise read, is refused here rather than
        // resolved. `\` and `/` are both separators to this platform, and a leading `\??\` or `\\`
        // would leave the directory the handle names.
        if wide.is_empty()
            || wide.contains(&(b'\\' as u16))
            || wide.contains(&(b'/' as u16))
            || wide.contains(&0)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a name opened relative to a directory is one component",
            ));
        }
        let length = u16::try_from(wide.len() * 2).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "the name is too long")
        })?;
        let object_name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: wide.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: u32::try_from(std::mem::size_of::<OBJECT_ATTRIBUTES>()).unwrap_or(0),
            RootDirectory: directory.as_raw_handle(),
            ObjectName: &raw const object_name,
            // Case-insensitive, as every path on this platform is by default.
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut handle: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
        let mut status_block: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: `handle` and `status_block` are live out parameters; `attributes` points at
        // `object_name`, whose buffer is `wide`, and all three are locals that live to the end of
        // this function, past the call. `directory` is a handle borrowed for this call and used as
        // the root the name resolves against. The options open an existing name only, so the call
        // creates nothing.
        let status = unsafe {
            NtOpenFile(
                &raw mut handle,
                FILE_GENERIC_READ,
                &raw const attributes,
                &raw mut status_block,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        if status == STATUS_SUCCESS {
            // SAFETY: the call above filled `handle` with a file handle this owns and closes once.
            return Ok(Some(unsafe {
                std::fs::File::from_raw_handle(handle.cast())
            }));
        }
        // A name whose removal is pending is retired: it stays under its name until the last
        // handle on it is closed, nothing can open it meanwhile, and the Win32 code for that is the
        // one a refusing access list gets, so it is told apart here and not after the mapping.
        if status == STATUS_OBJECT_NAME_NOT_FOUND
            || status == STATUS_OBJECT_PATH_NOT_FOUND
            || status == STATUS_DELETE_PENDING
        {
            return Ok(None);
        }
        // SAFETY: the status is the one the call returned; this only maps it to a Win32 code.
        let code = unsafe { RtlNtStatusToDosError(status) };
        Err(std::io::Error::from_raw_os_error(code.cast_signed()))
    }

    /// The limit flags of the job this process runs in, or `None` when it runs in no job.
    ///
    /// The environment's starter reads this to check the job the Task Scheduler runs it in: what
    /// it creates is to outlive the starter, so it must not be left inside a job that kills its
    /// members when that job closes.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the job cannot be queried.
    pub fn current_job_limit_flags() -> std::io::Result<Option<u32>> {
        use windows_sys::Win32::System::JobObjects::{
            IsProcessInJob, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
        };

        let mut in_job: windows_sys::core::BOOL = 0;
        // SAFETY: the process handle is a pseudo-handle that needs no release, the second argument
        // is null to ask about any job, and `in_job` is a live out parameter.
        let asked =
            unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &raw mut in_job) };
        if asked == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if in_job == 0 {
            return Ok(None);
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let size =
            u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(0);
        // SAFETY: a null job handle queries the job this process is in, which the call above
        // confirmed it has; `info` is a live buffer of the size passed, and the return length is
        // not wanted.
        let read = unsafe {
            QueryInformationJobObject(
                std::ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                size,
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Some(info.BasicLimitInformation.LimitFlags))
    }

    /// The object's owner only, with inheritance blocked and children covered.
    ///
    /// `D:P` makes the list protected, so no inherited entry from the user profile widens it.
    /// `(A;;GA;;;OW)` grants everything to OWNER RIGHTS, which resolves to whoever owns the object:
    /// the process that created the directory, which is this user. `(A;OICIIO;GA;;;CO)` is
    /// inherit-only and names CREATOR OWNER, the placeholder that becomes the owner's own entry on
    /// each file and directory created beneath, so a payload file is owner-only without a second call
    /// per file.
    const OWNER_ONLY_DESCRIPTOR: &str = "D:P(A;;GA;;;OW)(A;OICIIO;GA;;;CO)";

    /// The accounts an entry in one of these directories may name.
    ///
    /// `S-1-5-18` is the local system and `S-1-5-32-544` the local administrators group: both already
    /// hold the machine, and nothing this host does can keep them out. `S-1-3-0` is CREATOR OWNER and
    /// `S-1-3-4` is OWNER RIGHTS, the two placeholders that resolve to the object's owner, which is
    /// this user. The owner itself is trusted separately. Every other account is a refusal.
    const TRUSTED_ACCOUNTS: &[&str] = &["S-1-5-18", "S-1-5-32-544", "S-1-3-0", "S-1-3-4"];

    /// `NT SERVICE\TrustedInstaller`, the servicing stack's account, which owns the system's own
    /// folders: `C:\` among them on a default install. Only SYSTEM runs as it. It is trusted as the
    /// owner of, and in the list of, a directory that lies above a boundary directory, as the
    /// boundary crate's own walk above an installation's trees counts it a system owner, and nowhere
    /// else.
    const TRUSTED_INSTALLER: &str =
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

    /// An entry that grants access.
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    /// An entry that denies access, which cannot widen anything.
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    /// An entry that records an access attempt.
    const SYSTEM_AUDIT_ACE_TYPE: u8 = 2;
    /// An entry that raises an alarm on an access attempt.
    const SYSTEM_ALARM_ACE_TYPE: u8 = 3;

    /// Why an access-control list was not accepted.
    #[derive(Debug)]
    pub enum AccessListRefusal {
        /// The list could not be read, which is a storage failure rather than a policy one.
        Unreadable(String),
        /// The list was read and does not meet the policy.
        Policy(String),
    }

    impl AccessListRefusal {
        /// Says why the list was not accepted.
        fn into_detail(self) -> String {
            match self {
                Self::Unreadable(detail) | Self::Policy(detail) => detail,
            }
        }
    }

    /// Creates a directory whose access-control list names its owner and nothing else, and says
    /// whether it did.
    ///
    /// An existing directory is left alone, and `false` returned: the caller checks the list it
    /// already carries.
    ///
    /// # Errors
    ///
    /// Returns an error when the list cannot be built or the directory cannot be created.
    pub(super) fn create_owner_only_directory(path: &Path) -> Result<bool> {
        create_directory_with_list(path, OWNER_ONLY_DESCRIPTOR)
    }

    /// Creates a directory with one explicit access-control list, written as SDDL, and says
    /// whether it did. An existing directory is left alone, and `false` returned.
    ///
    /// # Errors
    ///
    /// Returns an error when the list cannot be built or the directory cannot be created.
    pub(crate) fn create_directory_with_list(path: &Path, descriptor: &str) -> Result<bool> {
        let wide_path =
            kr_flush::native_name(path).map_err(|error| IpcError::io("create", path, error))?;
        let wide_descriptor = wide_str(descriptor);
        let mut built: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: both pointers are null-terminated wide buffers this function owns for the whole
        // call, `built` is a live out parameter, and the size parameter is optional.
        let parsed = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_descriptor.as_ptr(),
                SDDL_REVISION_1,
                &raw mut built,
                std::ptr::null_mut(),
            )
        };
        if parsed == 0 {
            return Err(IpcError::io(
                "create",
                path,
                std::io::Error::last_os_error(),
            ));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: built,
            bInheritHandle: 0,
        };
        // SAFETY: `wide_path` is a null-terminated wide buffer this function owns, and `attributes`
        // points at a descriptor that stays live until it is freed below.
        let created = unsafe { CreateDirectoryW(wide_path.as_ptr(), &raw const attributes) };
        let failure = (created == 0).then(std::io::Error::last_os_error);
        // SAFETY: `built` was allocated by the conversion above and is freed exactly once.
        unsafe {
            LocalFree(built.cast());
        }
        match failure {
            None => Ok(true),
            // An existing staging directory is the ordinary case on every start after the first. Its
            // list is checked by the caller rather than replaced here.
            Some(error) if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS.cast_signed()) => {
                Ok(false)
            }
            Some(error) => Err(IpcError::io("create", path, error)),
        }
    }

    /// The descriptor of a file this host writes owner-only, as SDDL, for the account whose
    /// identifier is written `user`.
    ///
    /// The account owns the file, and the list is protected, so nothing its directory passes down
    /// reaches it, and names three accounts, each with every right: that account, the local system
    /// and the administrators group. The reader trusts the last two, as it trusts the machine they
    /// run, and an account that holds the machine is not one a file can be closed to.
    fn owner_only_file_descriptor(user: &str) -> String {
        format!("O:{user}D:P(A;;GA;;;{user})(A;;GA;;;SY)(A;;GA;;;BA)")
    }

    /// Creates the new file an owner-only writer fills, with its access list in the call that
    /// creates it, and reads the list back before the caller writes the first byte.
    ///
    /// No handle to the file can exist before the list does, so no account that its directory
    /// admits can hold one that outlives it. The read back refuses an owner this account could not
    /// make, a missing list, an entry for an account the reader refuses and, by the file's own
    /// descriptor, a list that is not protected. It does not compare the list with the one asked
    /// for. After a refusal the removal of the file is tried, and nothing is written to it.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be created, or when the read back refuses the list it
    /// carries.
    pub(super) fn create_owner_only_file(path: &Path) -> Result<std::fs::File> {
        let refused = |detail: String| IpcError::io("create", path, std::io::Error::other(detail));
        let user = TokenAccounts::read()
            .and_then(|accounts| {
                sid_text(accounts.user()).ok_or_else(|| {
                    AccessListRefusal::Unreadable(
                        "this process's own account could not be written out".to_owned(),
                    )
                })
            })
            .map_err(|refusal| refused(refusal.into_detail()))?;
        #[cfg(test)]
        let descriptor = super::tests::DESCRIPTOR
            .with(|chosen| chosen.borrow().clone())
            .unwrap_or_else(|| owner_only_file_descriptor(&user));
        #[cfg(not(test))]
        let descriptor = owner_only_file_descriptor(&user);
        let file = create_file_with_descriptor(path, &descriptor)
            .map_err(|error| IpcError::io("create", path, error))?;
        if let Err(refusal) = check_new_file_list(&file, &path.display().to_string()) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(refused(format!(
                "the file was made with an access list this host does not accept, so nothing is \
                 written to it: {}",
                refusal.into_detail()
            )));
        }
        Ok(file)
    }

    /// Reads back the list a file just made carries: the accounts it names are checked as the
    /// reader checks them, and the file's own descriptor must say the list is protected.
    fn check_new_file_list(
        file: &std::fs::File,
        what: &str,
    ) -> std::result::Result<(), AccessListRefusal> {
        use std::os::windows::io::AsHandle as _;

        check_access_list(file.as_handle(), what, false)?;
        if list_is_protected(file.as_handle())? {
            return Ok(());
        }
        Err(AccessListRefusal::Policy(format!(
            "{what} inherits its access-control list from the directory above it, which can widen \
             it at any time"
        )))
    }

    /// Reads from the kernel's own descriptor whether the discretionary list of an opened file is
    /// protected from what its directory passes down.
    ///
    /// The call [`check_access_list`] reads through reported protected the one list shape that was
    /// measured: a list made without protection or the mark of automatic inheritance, with no
    /// inherited entry. It could not tell that list from a protected one.
    fn list_is_protected(
        handle: BorrowedHandle<'_>,
    ) -> std::result::Result<bool, AccessListRefusal> {
        let descriptor = query_descriptor(
            handle,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        )?;
        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: the descriptor is the one the kernel wrote into this buffer, and both out
        // parameters are live.
        let read = unsafe {
            GetSecurityDescriptorControl(
                descriptor.as_ptr().cast_mut().cast(),
                &raw mut control,
                &raw mut revision,
            )
        };
        if read == 0 {
            return Err(AccessListRefusal::Unreadable(format!(
                "the control of its security descriptor could not be read: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }

    /// Checks the access-control list of an opened directory.
    ///
    /// `what` names the directory in the refusal. `require_protected` additionally demands a protected
    /// list, which is the check for a boundary directory: nothing above it can widen it later. A
    /// directory beneath one of those inherits the owner entry from it by design, so its list is
    /// checked for the accounts it names and not for protection.
    ///
    /// # Errors
    ///
    /// Returns [`AccessListRefusal::Unreadable`] when the list cannot be read and [`AccessListRefusal::Policy`] when it
    /// names an account this host does not trust.
    pub fn check_access_list(
        handle: BorrowedHandle<'_>,
        what: &str,
        require_protected: bool,
    ) -> std::result::Result<(), AccessListRefusal> {
        check_list(handle, what, Check::Boundary { require_protected })
    }

    /// Checks the access-control list of an opened directory that lies above a boundary directory.
    ///
    /// Such a directory is not this installation's: a profile's own folder and the folders above it
    /// carry entries for other accounts to read and to pass through, and those are fine. What is
    /// refused is a list that lets an account this host does not trust replace the directory, or
    /// change who can reach it: delete it or what it holds, write its list, or take its ownership,
    /// where the entry applies to the directory itself. A directory owned by such an account is
    /// refused, because an owner can always write its list. Entries that only the directory's
    /// children inherit are not read.
    ///
    /// # Errors
    ///
    /// Returns [`AccessListRefusal::Unreadable`] when the list cannot be read and
    /// [`AccessListRefusal::Policy`] when it lets an account this host does not trust replace the
    /// directory or change who can reach it.
    pub fn check_ancestor_access_list(
        handle: BorrowedHandle<'_>,
        what: &str,
    ) -> std::result::Result<(), AccessListRefusal> {
        check_list(handle, what, Check::Ancestor)
    }

    /// What a list is read for.
    #[derive(Clone, Copy)]
    enum Check {
        /// The directory is a boundary this host keeps: nothing but its owner and the machine's own
        /// accounts may be named in it, and a protected list may be required.
        Boundary { require_protected: bool },
        /// The directory lies above one: it must not let another account replace it.
        Ancestor,
    }

    /// The rights that replace a directory, or let an account take them: remove it or what it
    /// holds, write its list, or take it over.
    const ANCESTOR_CHANGES: u32 = DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER;

    fn check_list(
        handle: BorrowedHandle<'_>,
        what: &str,
        check: Check,
    ) -> std::result::Result<(), AccessListRefusal> {
        let mut owner: PSID = std::ptr::null_mut();
        let mut list: *mut ACL = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: the handle is borrowed for the whole call and was opened for reading, which on
        // Windows carries the right to read the list. The three out parameters are live, and the two
        // this host does not ask for are null, which the function documents as "do not return this".
        let status = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &raw mut owner,
                std::ptr::null_mut(),
                &raw mut list,
                std::ptr::null_mut(),
                &raw mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(AccessListRefusal::Unreadable(format!(
                "the access-control list of {what} could not be read: {}",
                std::io::Error::from_raw_os_error(status.cast_signed())
            )));
        }
        let outcome = evaluate(owner, list, descriptor, what, check);
        // SAFETY: the descriptor came from the call above and is freed exactly once. `owner` and
        // `list` point into it and are not used after this.
        unsafe {
            LocalFree(descriptor.cast());
        }
        outcome
    }

    /// Gives an opened file a protected list that names its owner and nothing else.
    ///
    /// The list the file inherited is replaced, and the new one is protected, so a change to what
    /// its directory passes down later does not reach the file. `OW` is OWNER RIGHTS, which resolves
    /// to whoever owns the file: the account that created it. The handle must have been opened with
    /// the right to write the list.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the list cannot be built or set.
    pub fn protect_with_owner_only_list(handle: BorrowedHandle<'_>) -> std::io::Result<()> {
        let wide_descriptor = wide_str("D:P(A;;GA;;;OW)");
        let mut built: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: the text is a null-terminated wide buffer this function owns for the call, `built`
        // is a live out parameter, and the size parameter is optional.
        let parsed = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_descriptor.as_ptr(),
                SDDL_REVISION_1,
                &raw mut built,
                std::ptr::null_mut(),
            )
        };
        if parsed == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut list: *mut ACL = std::ptr::null_mut();
        // SAFETY: the descriptor was just built, and the three out parameters are live.
        let got = unsafe {
            GetSecurityDescriptorDacl(built, &raw mut present, &raw mut list, &raw mut defaulted)
        };
        let outcome = if got == 0 || present == 0 || list.is_null() {
            Err(std::io::Error::other(
                "the owner-only descriptor carries no list",
            ))
        } else {
            // SAFETY: the handle is borrowed for the whole call, `list` points into the descriptor
            // built above, which is alive until it is freed below, and the other parts are not set.
            let status = unsafe {
                SetSecurityInfo(
                    handle.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    list,
                    std::ptr::null(),
                )
            };
            if status == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(std::io::Error::from_raw_os_error(status.cast_signed()))
            }
        };
        // SAFETY: the descriptor came from the conversion above and is freed exactly once.
        unsafe {
            LocalFree(built.cast());
        }
        outcome
    }

    /// Applies the policy to a list that has been read.
    fn evaluate(
        owner: PSID,
        list: *mut ACL,
        descriptor: PSECURITY_DESCRIPTOR,
        what: &str,
        check: Check,
    ) -> std::result::Result<(), AccessListRefusal> {
        if owner.is_null() {
            return Err(AccessListRefusal::Policy(format!(
                "{what} records no owner"
            )));
        }
        if matches!(
            check,
            Check::Boundary {
                require_protected: true
            }
        ) {
            let mut control: u16 = 0;
            let mut revision: u32 = 0;
            // SAFETY: the descriptor is the one just read, and both out parameters are live.
            let read = unsafe {
                GetSecurityDescriptorControl(descriptor, &raw mut control, &raw mut revision)
            };
            if read == 0 {
                return Err(AccessListRefusal::Unreadable(format!(
                    "the access-control list of {what} could not be inspected: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if control & SE_DACL_PROTECTED == 0 {
                return Err(AccessListRefusal::Policy(format!(
                    "{what} inherits its access-control list from the directory above it, which can \
                     widen it at any time"
                )));
            }
        }
        // A missing list is not an empty one: an object with no list at all grants every account full
        // access, which is the widest answer Windows has.
        if list.is_null() {
            return Err(AccessListRefusal::Policy(format!(
                "{what} carries no access-control list, which grants every account full access"
            )));
        }
        let accounts = TokenAccounts::read()?;
        let mut trusted = Vec::with_capacity(TRUSTED_ACCOUNTS.len());
        for text in TRUSTED_ACCOUNTS {
            trusted.push(OwnedSid::parse(text)?);
        }
        if matches!(check, Check::Ancestor) {
            trusted.push(OwnedSid::parse(TRUSTED_INSTALLER)?);
        }
        // Two different rules, so they are two different predicates. The owner has to be an account
        // this process could have created the directory as. The machine's own accounts are trusted
        // to *hold* the directory, which nothing can prevent, but a directory owned by one of them is
        // not one this host created.
        let is_owner = |sid: PSID| could_have_created(sid, &accounts);
        let permitted = |sid: PSID| {
            is_owner(sid) || trusted.iter().any(|account| equal(sid, account.as_psid()))
        };
        match check {
            Check::Boundary { .. } if !is_owner(owner) => {
                return Err(AccessListRefusal::Policy(format!(
                    "{what} belongs to {}, and this host runs as another account",
                    describe(owner)
                )));
            }
            Check::Ancestor if !permitted(owner) => {
                return Err(AccessListRefusal::Policy(format!(
                    "{what} belongs to {}, which can change who reaches it",
                    describe(owner)
                )));
            }
            _ => {}
        }
        // SAFETY: `list` points at the list inside the descriptor read above.
        let count = unsafe { (*list).AceCount };
        for index in 0..u32::from(count) {
            let mut entry: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `list` is live and `index` is below the entry count it reported.
            let got = unsafe { GetAce(list, index, &raw mut entry) };
            if got == 0 || entry.is_null() {
                return Err(AccessListRefusal::Unreadable(format!(
                    "entry {index} of the access-control list of {what} could not be read: {}",
                    std::io::Error::last_os_error()
                )));
            }
            // SAFETY: every entry in a list begins with its header.
            let header = unsafe { std::ptr::read(entry.cast::<ACE_HEADER>()) };
            match header.AceType {
                // A denial, an audit and an alarm grant nothing.
                ACCESS_DENIED_ACE_TYPE | SYSTEM_AUDIT_ACE_TYPE | SYSTEM_ALARM_ACE_TYPE => continue,
                ACCESS_ALLOWED_ACE_TYPE => {}
                // A callback or conditional entry can grant access on terms this host does not read.
                // Refusing it is the answer that cannot be wrong.
                other => {
                    return Err(AccessListRefusal::Policy(format!(
                        "the access-control list of {what} carries a type-{other} entry, which this \
                         host does not evaluate"
                    )));
                }
            }
            // SAFETY: the identifier of an allowed entry begins at the offset of `SidStart` within it,
            // inside the list this pointer came from.
            let sid: PSID = unsafe {
                entry
                    .cast::<u8>()
                    .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
            }
            .cast();
            match check {
                Check::Boundary { .. } if !permitted(sid) => {
                    return Err(AccessListRefusal::Policy(format!(
                        "the access-control list of {what} grants access to {}, which is neither \
                         its owner nor an account that already holds this machine",
                        describe(sid)
                    )));
                }
                Check::Ancestor if !permitted(sid) => {
                    // SAFETY: the entry is an allow, whose mask lies inside the list this pointer
                    // came from.
                    let mask = file_rights(unsafe {
                        std::ptr::read_unaligned(
                            entry
                                .cast::<u8>()
                                .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, Mask))
                                .cast::<u32>(),
                        )
                    });
                    let for_children_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
                    if !for_children_only && mask & ANCESTOR_CHANGES != 0 {
                        return Err(AccessListRefusal::Policy(format!(
                            "the access-control list of {what} lets {} replace it or change who \
                             reaches it",
                            describe(sid)
                        )));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Every class of a file's security descriptor that decides who can reach the file and that
    /// needs no privilege to read: the owner, the discretionary list, the mandatory label, resource
    /// attributes, central access policy identifiers, the process trust label and access filters.
    /// Audit entries are not asked for: reading them needs a privilege, and they grant and deny
    /// nothing.
    const ACCESS_CLASSES: u32 = OWNER_SECURITY_INFORMATION
        | DACL_SECURITY_INFORMATION
        | LABEL_SECURITY_INFORMATION
        | ATTRIBUTE_SECURITY_INFORMATION
        | SCOPE_SECURITY_INFORMATION
        | PROCESS_TRUST_LABEL_SECURITY_INFORMATION.cast_unsigned()
        | ACCESS_FILTER_SECURITY_INFORMATION.cast_unsigned();

    /// Who can reach a file, as its security descriptor and its encryption say.
    ///
    /// A file is replaced by writing a new file in its directory and renaming it over the old one,
    /// and the new file carries what Windows gives a file created there, not what the old one
    /// carried. Two readings are equal when everything that decides access is equal, as the file
    /// system stores it: the owner; the discretionary list's protection, whether it records
    /// inheritance, and its entries in order, each an allow or a deny with its flags, its account
    /// and its rights, generic rights read as the file rights they stand for, or that there is no
    /// list at all; and the system list's protection, whether it records inheritance, and its
    /// mandatory label entries in order, each label's mask read as the policy it is. Nothing else is
    /// compared, because nothing else is read: a file carrying any other control that decides access
    /// is refused instead (see [`FileAccess::read`]).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FileAccess {
        owner: Account,
        discretionary: AccessList,
        system: SystemList,
    }

    /// The discretionary list: whether it is protected from what its directory passes down and
    /// whether it records which entries it inherited, both of which the descriptor states even
    /// where there is no list, and its entries in the order access is decided by, or `None` for no
    /// list at all, which grants every account everything.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct AccessList {
        protected: bool,
        records_inheritance: bool,
        entries: Option<Vec<AccessEntry>>,
    }

    /// The part of the system list that decides access: its protection, whether it records which
    /// labels it inherited, and its mandatory labels in order.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SystemList {
        protected: bool,
        records_inheritance: bool,
        labels: Vec<AccessEntry>,
    }

    /// One entry of a discretionary list, or one mandatory label.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct AccessEntry {
        kind: EntryKind,
        /// The entry's own flags, inheritance among them.
        flags: u8,
        /// The rights an allow or a deny names, generic rights read as file rights; for a label,
        /// its policy, as it is.
        mask: u32,
        account: Account,
    }

    impl AccessEntry {
        /// Returns true when the entry came from the directory above rather than being set here.
        fn is_inherited(&self) -> bool {
            u32::from(self.flags) & INHERITED_ACE != 0
        }
    }

    /// What an entry does.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum EntryKind {
        /// It grants the rights it names.
        Allow,
        /// It denies the rights it names.
        Deny,
        /// It is the file's mandatory integrity label.
        Label,
    }

    /// An account, as the bytes of the security identifier that names it.
    #[derive(Clone, PartialEq, Eq)]
    struct Account(Vec<u8>);

    impl std::fmt::Debug for Account {
        /// Written the way Windows writes one, `S-1-5-18`, when the bytes hold one.
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let bytes = &self.0;
            if bytes.len() < 8 || bytes.len() != 8 + 4 * usize::from(bytes[1]) {
                return write!(formatter, "an account of {} bytes", bytes.len());
            }
            let authority = bytes[2..8]
                .iter()
                .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
            write!(formatter, "S-{}-{authority}", bytes[0])?;
            for part in bytes[8..].chunks_exact(4) {
                write!(
                    formatter,
                    "-{}",
                    u32::from_le_bytes([part[0], part[1], part[2], part[3]])
                )?;
            }
            Ok(())
        }
    }

    impl FileAccess {
        /// Reads who can reach the file an open handle holds.
        ///
        /// The handle has to hold `READ_CONTROL` and `FILE_READ_ATTRIBUTES`. Every class
        /// `ACCESS_CLASSES` names is asked for in one query, and a query that fails is a read that
        /// failed, never a file that carries nothing.
        ///
        /// # Errors
        ///
        /// Returns [`AccessListRefusal::Unreadable`] when the file's attributes or descriptor cannot
        /// be read, and [`AccessListRefusal::Policy`] when the file carries a control this host does
        /// not evaluate: a discretionary entry other than an allow or a deny (a callback, conditional,
        /// object or compound entry), a resource attribute, a central access policy, a process trust
        /// label, an access filter or any other entry in the system list but a label, or encryption,
        /// because who can read an encrypted file depends on keys no descriptor shows.
        pub fn read(file: &std::fs::File) -> std::result::Result<Self, AccessListRefusal> {
            use std::os::windows::fs::MetadataExt as _;
            use std::os::windows::io::AsHandle as _;

            let attributes = file
                .metadata()
                .map_err(|error| {
                    AccessListRefusal::Unreadable(format!(
                        "its attributes could not be read: {error}"
                    ))
                })?
                .file_attributes();
            if attributes & FILE_ATTRIBUTE_ENCRYPTED != 0 {
                return Err(AccessListRefusal::Policy(
                    "it is encrypted, and who can read an encrypted file depends on keys this host \
                     does not read"
                        .to_owned(),
                ));
            }
            let descriptor = query_descriptor(file.as_handle(), ACCESS_CLASSES)?;
            read_descriptor(&descriptor)
        }

        /// Opens the file at `path` with the rights [`FileAccess::read`] needs and nothing more,
        /// sharing everything, and reads it.
        ///
        /// A link at the path is followed, as the readers of the other platforms follow one.
        ///
        /// # Errors
        ///
        /// As [`FileAccess::read`], and [`AccessListRefusal::Unreadable`] when the file cannot be
        /// opened.
        pub fn of(path: &Path) -> std::result::Result<Self, AccessListRefusal> {
            use std::os::windows::fs::OpenOptionsExt as _;

            let file = std::fs::OpenOptions::new()
                .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(path)
                .map_err(|error| {
                    AccessListRefusal::Unreadable(format!(
                        "it could not be opened to read who can reach it: {error}"
                    ))
                })?;
            Self::read(&file)
        }

        /// Returns true when the file's descriptor records nothing set on the file itself: there is
        /// a discretionary list with entries, neither list is protected from the directory, and in
        /// each list that records inheritance every entry is marked inherited.
        ///
        /// That is the shape of what a file created in its directory carries. A list records which
        /// entries it inherited only when it is automatically inherited: one written the older way,
        /// as every file under some profiles is, marks no entry inherited whatever its origin, so
        /// from it this cannot tell, and says nothing against the file. The comparison of a
        /// replacement with the file it replaces decides there, as it does for a directory whose
        /// list changed since the file inherited from it and for a file moved in from elsewhere.
        #[must_use]
        pub fn records_nothing_set_here(&self) -> bool {
            let list = &self.discretionary;
            let Some(entries) = &list.entries else {
                return false;
            };
            let set_here = |recorded: bool, entries: &[AccessEntry]| {
                recorded && entries.iter().any(|entry| !entry.is_inherited())
            };
            !list.protected
                && !entries.is_empty()
                && !self.system.protected
                && !set_here(list.records_inheritance, entries)
                && !set_here(self.system.records_inheritance, &self.system.labels)
        }

        /// Returns true when the file belongs to the account this process gives the files it
        /// creates, which is the owner a replacement written by this process would have.
        ///
        /// # Errors
        ///
        /// Returns [`AccessListRefusal::Unreadable`] when this process's own token cannot be read.
        pub fn is_owned_as_new_files_are(&self) -> std::result::Result<bool, AccessListRefusal> {
            let accounts = TokenAccounts::read()?;
            let owner = account_in(accounts.owner(), &accounts.owner, usize::MAX)?;
            Ok(owner == self.owner)
        }
    }

    /// Reads the classes `classes` names of the security descriptor a handle holds, into a buffer
    /// aligned for it.
    fn query_descriptor(
        handle: BorrowedHandle<'_>,
        classes: u32,
    ) -> std::result::Result<Vec<u64>, AccessListRefusal> {
        let mut buffer = vec![0_u64; 128];
        // A descriptor can grow between the call that measures it and the call that reads it, so
        // the read is tried again with the size the last call asked for, a few times and no more.
        for _ in 0..4 {
            let length = u32::try_from(buffer.len() * 8).unwrap_or(u32::MAX);
            let mut needed: u32 = 0;
            // SAFETY: the handle is borrowed for the call; the buffer holds `length` bytes and is
            // aligned for a descriptor; `needed` is a live out parameter.
            let read = unsafe {
                GetKernelObjectSecurity(
                    handle.as_raw_handle(),
                    classes,
                    buffer.as_mut_ptr().cast(),
                    length,
                    &raw mut needed,
                )
            };
            if read != 0 {
                return Ok(buffer);
            }
            let error = std::io::Error::last_os_error();
            let wanted = usize::try_from(needed).unwrap_or(usize::MAX);
            if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed())
                || wanted <= buffer.len() * 8
            {
                return Err(AccessListRefusal::Unreadable(format!(
                    "its security descriptor could not be read: {error}"
                )));
            }
            buffer = vec![0_u64; wanted.div_ceil(8)];
        }
        Err(AccessListRefusal::Unreadable(
            "its security descriptor kept growing while it was read".to_owned(),
        ))
    }

    /// Reads what decides access out of a descriptor [`query_descriptor`] returned.
    fn read_descriptor(descriptor: &[u64]) -> std::result::Result<FileAccess, AccessListRefusal> {
        let pointer: PSECURITY_DESCRIPTOR = descriptor.as_ptr().cast_mut().cast();
        let failed = |what: &str| {
            AccessListRefusal::Unreadable(format!(
                "the {what} of its security descriptor could not be read: {}",
                std::io::Error::last_os_error()
            ))
        };
        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: the descriptor is the one the kernel wrote into this buffer, and both out
        // parameters are live.
        if unsafe { GetSecurityDescriptorControl(pointer, &raw mut control, &raw mut revision) }
            == 0
        {
            return Err(failed("control"));
        }
        let mut owner: PSID = std::ptr::null_mut();
        let mut defaulted: windows_sys::core::BOOL = 0;
        // SAFETY: as above; `owner` receives a pointer into the same buffer.
        if unsafe { GetSecurityDescriptorOwner(pointer, &raw mut owner, &raw mut defaulted) } == 0 {
            return Err(failed("owner"));
        }
        if owner.is_null() {
            return Err(AccessListRefusal::Policy("it records no owner".to_owned()));
        }
        let owner = account_in(owner, descriptor, usize::MAX)?;

        let mut present: windows_sys::core::BOOL = 0;
        let mut list: *mut ACL = std::ptr::null_mut();
        // SAFETY: as above; `list` receives a pointer into the same buffer, or null.
        if unsafe {
            GetSecurityDescriptorDacl(pointer, &raw mut present, &raw mut list, &raw mut defaulted)
        } == 0
        {
            return Err(failed("discretionary list"));
        }
        // No list at all grants every account full access, which is not the same as a list with no
        // entries, which grants nothing.
        let discretionary = AccessList {
            protected: control & SE_DACL_PROTECTED != 0,
            records_inheritance: control & SE_DACL_AUTO_INHERITED != 0,
            entries: if present == 0 || list.is_null() {
                None
            } else {
                Some(entries(list, descriptor, false)?)
            },
        };

        let mut system: *mut ACL = std::ptr::null_mut();
        // SAFETY: as above.
        if unsafe {
            GetSecurityDescriptorSacl(
                pointer,
                &raw mut present,
                &raw mut system,
                &raw mut defaulted,
            )
        } == 0
        {
            return Err(failed("system list"));
        }
        let labels = if present == 0 || system.is_null() {
            Vec::new()
        } else {
            entries(system, descriptor, true)?
        };
        Ok(FileAccess {
            owner,
            discretionary,
            system: SystemList {
                protected: control & SE_SACL_PROTECTED != 0,
                records_inheritance: control & SE_SACL_AUTO_INHERITED != 0,
                labels,
            },
        })
    }

    /// Reads every entry of a list inside `descriptor`, refusing one this host does not evaluate.
    ///
    /// `system` says which list it is: the discretionary list holds allows and denies, and the
    /// system list as it was asked for holds labels and the other controls, which are refused.
    fn entries(
        list: *const ACL,
        descriptor: &[u64],
        system: bool,
    ) -> std::result::Result<Vec<AccessEntry>, AccessListRefusal> {
        let name = if system {
            "system list"
        } else {
            "access-control list"
        };
        // SAFETY: `list` points at a list inside the descriptor the kernel wrote into `descriptor`.
        let count = unsafe { (*list).AceCount };
        let mut read = Vec::with_capacity(usize::from(count));
        for index in 0..u32::from(count) {
            let mut entry: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `list` is live and `index` is below the entry count it reported.
            if unsafe { GetAce(list, index, &raw mut entry) } == 0 || entry.is_null() {
                return Err(AccessListRefusal::Unreadable(format!(
                    "entry {index} of its {name} could not be read: {}",
                    std::io::Error::last_os_error()
                )));
            }
            // SAFETY: every entry in a list begins with its header.
            let header = unsafe { std::ptr::read_unaligned(entry.cast::<ACE_HEADER>()) };
            let kind = entry_kind(header.AceType, system).map_err(|kind| {
                AccessListRefusal::Policy(format!(
                    "its {name} carries {kind}, which this host does not evaluate"
                ))
            })?;
            // An allow, a deny and a label are laid out alike: the header, a mask, and then the
            // account's identifier.
            let mask_at = std::mem::offset_of!(ACCESS_ALLOWED_ACE, Mask);
            let account_at = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            let size = usize::from(header.AceSize);
            if size < account_at {
                return Err(AccessListRefusal::Unreadable(format!(
                    "entry {index} of its {name} is {size} bytes, too short to name an account"
                )));
            }
            // SAFETY: the entry is at least `account_at` bytes long, so its mask lies inside it.
            let mask =
                unsafe { std::ptr::read_unaligned(entry.cast::<u8>().add(mask_at).cast::<u32>()) };
            // SAFETY: as above; the identifier starts at `account_at` inside the entry.
            let sid: PSID = unsafe { entry.cast::<u8>().add(account_at) }.cast();
            let account = account_in(sid, descriptor, size - account_at)?;
            read.push(AccessEntry {
                kind,
                flags: header.AceFlags,
                mask: if kind == EntryKind::Label {
                    mask
                } else {
                    file_rights(mask)
                },
                account,
            });
        }
        Ok(read)
    }

    /// Says what an entry of this type is, or names it as one this host does not evaluate.
    fn entry_kind(kind: u8, system: bool) -> std::result::Result<EntryKind, String> {
        use windows_sys::Win32::System::SystemServices::{
            SYSTEM_ACCESS_FILTER_ACE_TYPE, SYSTEM_MANDATORY_LABEL_ACE_TYPE,
            SYSTEM_PROCESS_TRUST_LABEL_ACE_TYPE, SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE,
            SYSTEM_SCOPED_POLICY_ID_ACE_TYPE,
        };

        let code = u32::from(kind);
        match (system, kind) {
            (false, ACCESS_ALLOWED_ACE_TYPE) => Ok(EntryKind::Allow),
            (false, ACCESS_DENIED_ACE_TYPE) => Ok(EntryKind::Deny),
            (true, _) if code == SYSTEM_MANDATORY_LABEL_ACE_TYPE => Ok(EntryKind::Label),
            (true, _) if code == SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE => {
                Err("a resource attribute".to_owned())
            }
            (true, _) if code == SYSTEM_SCOPED_POLICY_ID_ACE_TYPE => {
                Err("a central access policy".to_owned())
            }
            (true, _) if code == SYSTEM_PROCESS_TRUST_LABEL_ACE_TYPE => {
                Err("a process trust label".to_owned())
            }
            (true, _) if code == SYSTEM_ACCESS_FILTER_ACE_TYPE => {
                Err("an access filter".to_owned())
            }
            (_, other) => Err(format!("a type-{other} entry")),
        }
    }

    /// Reads a mask of an allow or a deny as the file rights it names, each generic right replaced
    /// by the file rights it stands for, so an entry written with a generic right and one written
    /// with the rights it means read the same.
    fn file_rights(mask: u32) -> u32 {
        let mut rights = mask & !(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE | GENERIC_ALL);
        for (generic, specific) in [
            (GENERIC_READ, FILE_GENERIC_READ),
            (GENERIC_WRITE, FILE_GENERIC_WRITE),
            (GENERIC_EXECUTE, FILE_GENERIC_EXECUTE),
            (GENERIC_ALL, FILE_ALL_ACCESS),
        ] {
            if mask & generic != 0 {
                rights |= specific;
            }
        }
        rights
    }

    /// Copies the identifier at `sid` out of `buffer`, checking that it is a valid identifier that
    /// lies wholly inside the buffer and inside the `room` its entry leaves for it.
    fn account_in(
        sid: PSID,
        buffer: &[u64],
        room: usize,
    ) -> std::result::Result<Account, AccessListRefusal> {
        let unreadable =
            || AccessListRefusal::Unreadable("it names an account that is not whole".to_owned());
        let start = buffer.as_ptr() as usize;
        let end = start + buffer.len() * 8;
        let at = sid as usize;
        // The fixed part of an identifier is eight bytes, which is as much as the check of its
        // validity reads before it knows how long the identifier is.
        if sid.is_null() || at < start || at.saturating_add(8) > end || room < 8 {
            return Err(unreadable());
        }
        // SAFETY: the identifier's fixed part lies inside the buffer, as checked above.
        if unsafe { IsValidSid(sid) } == 0 {
            return Err(unreadable());
        }
        // SAFETY: the identifier is valid, so its length is read from its own fixed part.
        let length = usize::try_from(unsafe { GetLengthSid(sid) }).unwrap_or(usize::MAX);
        if length > room || at.saturating_add(length) > end {
            return Err(unreadable());
        }
        // SAFETY: the identifier's `length` bytes lie inside the buffer, as checked above, and the
        // buffer outlives the copy.
        Ok(Account(
            unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec(),
        ))
    }

    /// A security identifier this module allocated.
    struct OwnedSid(PSID);

    impl OwnedSid {
        /// Resolves one identifier written in the numeric form.
        fn parse(text: &str) -> std::result::Result<Self, AccessListRefusal> {
            let wide = wide_str(text);
            let mut sid: PSID = std::ptr::null_mut();
            // SAFETY: `wide` is a null-terminated wide buffer this function owns for the call, and
            // `sid` is a live out parameter.
            let parsed = unsafe { ConvertStringSidToSidW(wide.as_ptr(), &raw mut sid) };
            if parsed == 0 || sid.is_null() {
                return Err(AccessListRefusal::Unreadable(format!(
                    "the account {text} could not be resolved: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(Self(sid))
        }

        const fn as_psid(&self) -> PSID {
            self.0
        }
    }

    impl Drop for OwnedSid {
        fn drop(&mut self) {
            // SAFETY: the pointer came from the resolution above and is freed exactly once.
            unsafe {
                LocalFree(self.0.cast());
            }
        }
    }

    /// The Administrators group, as a security identifier's text.
    const ADMINISTRATORS: &str = "S-1-5-32-544";

    /// Whether an object owned by `owner` is one a process with `accounts` could have created: its
    /// owner is the process's user, the owner the process's new objects receive, or the
    /// Administrators group where the process's token holds that group enabled as one it may give
    /// what it creates. An elevated administrator's token holds it so, whatever default owner it
    /// was given, and a shell of Git for Windows gives its processes the user as default owner: a
    /// tree an elevated process made, owned by the group, is that administrator's own. A token
    /// filtered down to what a standard user holds keeps the group for denying access only.
    fn could_have_created(owner: PSID, accounts: &TokenAccounts) -> bool {
        equal(owner, accounts.user())
            || equal(owner, accounts.owner())
            || OwnedSid::parse(ADMINISTRATORS).is_ok_and(|administrators| {
                equal(owner, administrators.as_psid())
                    && accounts.holds_to_own(administrators.as_psid())
            })
    }

    /// The accounts this process could have created a directory as.
    struct TokenAccounts {
        /// The buffer holding this process's user identifier.
        user: Vec<u64>,
        /// The buffer holding the identifier new objects of this process are owned by.
        owner: Vec<u64>,
        /// The buffer holding this process's groups, with what each may be used for.
        groups: Vec<u64>,
    }

    impl TokenAccounts {
        /// Reads them from this process's own token.
        fn read() -> std::result::Result<Self, AccessListRefusal> {
            Self::of(&TokenHandle::open()?)
        }

        /// Reads them from a token.
        fn of(token: &TokenHandle) -> std::result::Result<Self, AccessListRefusal> {
            Ok(Self {
                user: token.information(TokenUser, std::mem::size_of::<TOKEN_USER>())?,
                owner: token.information(TokenOwner, std::mem::size_of::<TOKEN_OWNER>())?,
                groups: token.information(TokenGroups, std::mem::size_of::<TOKEN_GROUPS>())?,
            })
        }

        /// Whether the token holds `group` enabled and as one it may give what it creates as
        /// owner.
        fn holds_to_own(&self, group: PSID) -> bool {
            use windows_sys::Win32::System::SystemServices::{SE_GROUP_ENABLED, SE_GROUP_OWNER};

            let wanted = (SE_GROUP_ENABLED | SE_GROUP_OWNER).cast_unsigned();
            let bytes = self.groups.len() * 8;
            let entries = std::mem::offset_of!(TOKEN_GROUPS, Groups);
            let entry = std::mem::size_of::<SID_AND_ATTRIBUTES>();
            // SAFETY: the buffer holds a `TOKEN_GROUPS` the kernel wrote, aligned for it, and the
            // count is its first field.
            let count = unsafe { (*self.groups.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount };
            let count = usize::try_from(count).unwrap_or(usize::MAX);
            // Every entry the count names has to lie inside the buffer the kernel filled.
            if count
                .checked_mul(entry)
                .and_then(|length| length.checked_add(entries))
                .is_none_or(|end| end > bytes)
            {
                return false;
            }
            // SAFETY: the entries begin at the offset of `Groups` inside the buffer, and all
            // `count` of them lie inside it, as checked above.
            let first = unsafe { self.groups.as_ptr().cast::<u8>().add(entries) }
                .cast::<SID_AND_ATTRIBUTES>();
            (0..count).any(|index| {
                // SAFETY: `index` is below the count checked against the buffer above, and each
                // entry's identifier points into the same buffer, which outlives this read.
                let held = unsafe { std::ptr::read_unaligned(first.add(index)) };
                equal(held.Sid, group) && held.Attributes & wanted == wanted
            })
        }

        /// Returns this process's user, which points into the buffer this holds.
        fn user(&self) -> PSID {
            // SAFETY: the buffer holds a `TOKEN_USER` the kernel wrote, and a `Vec<u64>` is aligned
            // for the pointer inside it.
            unsafe { std::ptr::read(self.user.as_ptr().cast::<TOKEN_USER>()) }
                .User
                .Sid
        }

        /// Returns the owner new objects of this process receive.
        fn owner(&self) -> PSID {
            // SAFETY: the buffer holds a `TOKEN_OWNER` the kernel wrote, aligned as above.
            unsafe { std::ptr::read(self.owner.as_ptr().cast::<TOKEN_OWNER>()) }.Owner
        }
    }

    /// This process's own token, closed when it goes out of scope.
    struct TokenHandle(HANDLE);

    impl TokenHandle {
        /// Opens the token for reading.
        fn open() -> std::result::Result<Self, AccessListRefusal> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: the process handle is a pseudo-handle that needs no release, and `token` is a
            // live out parameter.
            let opened =
                unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
            if opened == 0 || token.is_null() {
                return Err(AccessListRefusal::Unreadable(format!(
                    "this process's own token could not be read: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(Self(token))
        }

        /// Reads one class of token information into an aligned buffer.
        fn information(
            &self,
            class: TOKEN_INFORMATION_CLASS,
            least: usize,
        ) -> std::result::Result<Vec<u64>, AccessListRefusal> {
            let mut needed: u32 = 0;
            // SAFETY: a null buffer with a zero length asks for the size, which is what this call is
            // for; `needed` is a live out parameter and the failure it returns is expected.
            let _ = unsafe {
                GetTokenInformation(self.0, class, std::ptr::null_mut(), 0, &raw mut needed)
            };
            let bytes = usize::try_from(needed).unwrap_or(0).max(least);
            let mut buffer = vec![0_u64; bytes.div_ceil(8).max(1)];
            let length = u32::try_from(buffer.len() * 8).unwrap_or(u32::MAX);
            // SAFETY: the buffer holds `length` bytes, which is at least the size the call above
            // reported, and `needed` is a live out parameter.
            let read = unsafe {
                GetTokenInformation(
                    self.0,
                    class,
                    buffer.as_mut_ptr().cast(),
                    length,
                    &raw mut needed,
                )
            };
            if read == 0 {
                return Err(AccessListRefusal::Unreadable(format!(
                    "this process's own accounts could not be read: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if usize::try_from(needed).unwrap_or(0) < least {
                return Err(AccessListRefusal::Unreadable(format!(
                    "this process's own token returned {needed} bytes where {least} were needed"
                )));
            }
            Ok(buffer)
        }
    }

    impl Drop for TokenHandle {
        fn drop(&mut self) {
            // SAFETY: the handle came from the open above and is closed exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Compares two identifiers, treating a missing one as no match.
    fn equal(left: PSID, right: PSID) -> bool {
        if left.is_null() || right.is_null() {
            return false;
        }
        // SAFETY: both pointers name live identifiers inside buffers this call does not outlive.
        unsafe { EqualSid(left, right) != 0 }
    }

    /// Names one identifier for a refusal.
    fn describe(sid: PSID) -> String {
        sid_text(sid).unwrap_or_else(|| "an account that could not be named".to_owned())
    }

    /// Writes one identifier the way Windows writes it, `S-1-5-18`, or says that it cannot.
    fn sid_text(sid: PSID) -> Option<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is live and `text` is a live out parameter.
        let converted = unsafe { ConvertSidToStringSidW(sid, &raw mut text) };
        if converted == 0 || text.is_null() {
            return None;
        }
        let mut length = 0_usize;
        // SAFETY: the buffer the conversion allocated is null-terminated, so the scan stops inside it.
        while unsafe { *text.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: the buffer holds `length` code units before its terminator.
        let described =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
        // SAFETY: the buffer came from the conversion above and is freed exactly once.
        unsafe {
            LocalFree(text.cast());
        }
        Some(described)
    }

    /// Encodes a string for the wide form of a Windows call.
    fn wide_str(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Creates a new file with one explicit security descriptor, written as SDDL, in the call that
    /// creates it, and returns it open for writing.
    ///
    /// The descriptor is the file's from its first moment, as [`create_directory_with_list`] makes a
    /// directory's: no handle to the file can exist before it, and no list is set by path
    /// afterwards. The handle can write and can read the list back, and shares reading, writing and
    /// deletion as an ordinary open does, so a program the list lets in can still read the file.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the descriptor cannot be built or the file cannot
    /// be created with it, and when a file is already at the name. A name that holds a NUL is
    /// refused before any file is made, and a long name is given as `kr_flush::native_name` gives
    /// it.
    pub(crate) fn create_file_with_descriptor(
        path: &Path,
        descriptor: &str,
    ) -> std::io::Result<std::fs::File> {
        use std::os::windows::io::FromRawHandle as _;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
        };

        let wide_path = kr_flush::native_name(path)?;
        let built = BuiltDescriptor::parse(descriptor)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: built.0,
            bInheritHandle: 0,
        };
        // SAFETY: `wide_path` is a null-terminated wide buffer this function owns for the call, and
        // `attributes` points at a descriptor that lives until `built` is dropped, after the call.
        let handle = unsafe {
            CreateFileW(
                wide_path.as_ptr(),
                GENERIC_WRITE | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &raw const attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the handle came from the creation above, is open, and is owned by nobody else:
        // the file takes it and closes it.
        let file = unsafe { std::fs::File::from_raw_handle(handle.cast()) };
        #[cfg(test)]
        super::tests::AFTER_CREATING.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook(path);
            }
        });
        Ok(file)
    }

    /// Sets the discretionary list of a file or a directory, written as SDDL, without carrying it
    /// to anything a directory already holds: the older call used here changes the one object it
    /// names.
    ///
    /// For this crate's tests: a file that inherited its list before its directory's changed, and
    /// a floor file whose list is set on the file itself. The owner-only writers make their files with
    /// the list in the creating call instead.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the descriptor cannot be built or set.
    #[cfg(test)]
    pub(crate) fn set_list_without_propagation(
        path: &Path,
        descriptor: &str,
    ) -> std::io::Result<()> {
        use windows_sys::Win32::Security::SetFileSecurityW;

        let wide_path = kr_flush::native_name(path)?;
        let built = BuiltDescriptor::parse(descriptor)?;
        // SAFETY: `wide_path` is a null-terminated wide buffer this function owns for the call, and
        // the descriptor lives until `built` is dropped, after the call.
        let set =
            unsafe { SetFileSecurityW(wide_path.as_ptr(), DACL_SECURITY_INFORMATION, built.0) };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// A security descriptor built from SDDL, freed when it goes out of scope.
    struct BuiltDescriptor(PSECURITY_DESCRIPTOR);

    impl BuiltDescriptor {
        fn parse(descriptor: &str) -> std::io::Result<Self> {
            let wide_descriptor = wide_str(descriptor);
            let mut built: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: the text is a null-terminated wide buffer this function owns for the call,
            // `built` is a live out parameter, and the size parameter is optional.
            let parsed = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide_descriptor.as_ptr(),
                    SDDL_REVISION_1,
                    &raw mut built,
                    std::ptr::null_mut(),
                )
            };
            if parsed == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(built))
        }
    }

    impl Drop for BuiltDescriptor {
        fn drop(&mut self) {
            // SAFETY: the descriptor was allocated by the conversion above and is freed once.
            unsafe {
                LocalFree(self.0.cast());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// This process's token again, as a primary token of its own this test may read and give
        /// another default owner.
        fn this_token_again() -> TokenHandle {
            use windows_sys::Win32::Security::{
                DuplicateTokenEx, SecurityImpersonation, TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE,
                TokenPrimary,
            };

            let mut original: HANDLE = std::ptr::null_mut();
            // SAFETY: the process handle is a pseudo-handle that needs no release, and `original`
            // is a live out parameter.
            let opened = unsafe {
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &raw mut original,
                )
            };
            assert!(opened != 0, "{}", std::io::Error::last_os_error());
            let original = TokenHandle(original);
            let mut copy: HANDLE = std::ptr::null_mut();
            // SAFETY: `original` is open for the call and `copy` is a live out parameter; no
            // attributes are given.
            let duplicated = unsafe {
                DuplicateTokenEx(
                    original.0,
                    TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
                    std::ptr::null(),
                    SecurityImpersonation,
                    TokenPrimary,
                    &raw mut copy,
                )
            };
            assert!(duplicated != 0, "{}", std::io::Error::last_os_error());
            TokenHandle(copy)
        }

        /// Whether a token is elevated: an administrator's that holds the Administrators group
        /// enabled, rather than filtered down to what a standard user holds.
        fn elevated(token: &TokenHandle) -> bool {
            use windows_sys::Win32::Security::{TOKEN_ELEVATION, TokenElevation};

            // The class has one length, and a buffer of any other is refused as the wrong length,
            // so it is read into the structure itself rather than into a rounded-up buffer.
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut returned: u32 = 0;
            // SAFETY: the token is open for querying, `elevation` is a live `TOKEN_ELEVATION` of
            // exactly the length given, and `returned` is a live out parameter.
            let read = unsafe {
                GetTokenInformation(
                    token.0,
                    TokenElevation,
                    std::ptr::from_mut(&mut elevation).cast(),
                    u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>()).unwrap_or(0),
                    &raw mut returned,
                )
            };
            assert!(
                read != 0,
                "the token's elevation: {}",
                std::io::Error::last_os_error()
            );
            elevation.TokenIsElevated != 0
        }

        /// KR-REQ-24.01: a process whose new objects are owned by its user, as a shell of Git for
        /// Windows gives them, could still have created a tree an elevated process made, owned by
        /// the Administrators group, when its own token is elevated: that token may give what it
        /// creates the group as owner. A token that is not elevated could not have, nor could any
        /// token another account's tree, and the user's own is accepted either way.
        #[test]
        fn an_elevated_token_owning_new_objects_as_its_user_could_create_as_administrators() {
            use windows_sys::Win32::Security::{SetTokenInformation, TOKEN_OWNER};

            let token = this_token_again();
            let accounts = TokenAccounts::of(&token).expect("reads the token");
            let owner = TOKEN_OWNER {
                Owner: accounts.user(),
            };
            // SAFETY: the token is open with the right to change its defaults, and the structure
            // points at the user's identifier inside `accounts`, which outlives the call.
            let set = unsafe {
                SetTokenInformation(
                    token.0,
                    TokenOwner,
                    std::ptr::from_ref(&owner).cast(),
                    u32::try_from(std::mem::size_of::<TOKEN_OWNER>()).unwrap_or(0),
                )
            };
            assert!(set != 0, "{}", std::io::Error::last_os_error());
            let accounts = TokenAccounts::of(&token).expect("reads the token again");
            assert!(
                equal(accounts.owner(), accounts.user()),
                "new objects are owned by the user"
            );
            let administrators = OwnedSid::parse("S-1-5-32-544").expect("the Administrators group");
            let users = OwnedSid::parse("S-1-5-32-545").expect("the Users group");
            assert!(could_have_created(accounts.user(), &accounts));
            assert_eq!(
                could_have_created(administrators.as_psid(), &accounts),
                elevated(&token),
                "the Administrators group exactly when the token is elevated"
            );
            assert!(!could_have_created(users.as_psid(), &accounts));
        }

        /// An account the tests name: the local system.
        fn system() -> Account {
            Account(vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0])
        }

        fn entry(kind: EntryKind, flags: u32, mask: u32) -> AccessEntry {
            AccessEntry {
                kind,
                flags: u8::try_from(flags).expect("an entry's flags fit a byte"),
                mask,
                account: system(),
            }
        }

        /// A generic right reads as the file rights it stands for, and a mask with none reads as
        /// it is.
        #[test]
        fn generic_rights_read_as_the_file_rights_they_stand_for() {
            assert_eq!(file_rights(GENERIC_ALL), FILE_ALL_ACCESS);
            assert_eq!(file_rights(GENERIC_READ), FILE_GENERIC_READ);
            assert_eq!(file_rights(GENERIC_WRITE), FILE_GENERIC_WRITE);
            assert_eq!(file_rights(GENERIC_EXECUTE), FILE_GENERIC_EXECUTE);
            assert_eq!(
                file_rights(GENERIC_READ | GENERIC_EXECUTE),
                FILE_GENERIC_READ | FILE_GENERIC_EXECUTE
            );
            assert_eq!(file_rights(FILE_ALL_ACCESS), FILE_ALL_ACCESS);
            assert_eq!(file_rights(FILE_GENERIC_READ), FILE_GENERIC_READ);
        }

        /// A descriptor records nothing set on the file itself only when a list is present with
        /// entries, neither list is protected, and every entry of a list that records inheritance
        /// is marked inherited: each case below changes one thing from the control, which records
        /// inheritance in both lists. A list written the older way records no inheritance, so an
        /// entry in it that is not marked inherited says nothing either way.
        #[test]
        fn only_a_list_that_records_inheritance_shows_an_entry_set_here() {
            fn entries(access: &mut FileAccess) -> &mut Vec<AccessEntry> {
                access
                    .discretionary
                    .entries
                    .as_mut()
                    .expect("the control has a list")
            }

            let control = FileAccess {
                owner: system(),
                discretionary: AccessList {
                    protected: false,
                    records_inheritance: true,
                    entries: Some(vec![entry(
                        EntryKind::Allow,
                        INHERITED_ACE,
                        FILE_ALL_ACCESS,
                    )]),
                },
                system: SystemList {
                    protected: false,
                    records_inheritance: true,
                    labels: vec![entry(EntryKind::Label, INHERITED_ACE, 1)],
                },
            };
            assert!(control.records_nothing_set_here());

            let changed = |change: &dyn Fn(&mut FileAccess)| {
                let mut access = control.clone();
                change(&mut access);
                access
            };
            for (what, access) in [
                (
                    "a protected list of inherited entries",
                    changed(&|access| access.discretionary.protected = true),
                ),
                (
                    "an entry set here",
                    changed(&|access| {
                        entries(access).push(entry(EntryKind::Deny, 0, FILE_GENERIC_WRITE));
                    }),
                ),
                ("an empty list", changed(&|access| entries(access).clear())),
                (
                    "no list",
                    changed(&|access| access.discretionary.entries = None),
                ),
                (
                    "a protected system list",
                    changed(&|access| access.system.protected = true),
                ),
                (
                    "a label set here",
                    changed(&|access| access.system.labels = vec![entry(EntryKind::Label, 0, 1)]),
                ),
            ] {
                assert!(!access.records_nothing_set_here(), "{what}");
                assert_ne!(access, control, "{what}");
            }
            let absent = changed(&|access| access.discretionary.entries = None);
            assert_ne!(
                absent,
                changed(&|access| entries(access).clear()),
                "no list is not an empty one"
            );

            // Where there is no list, the descriptor still says whether it is protected and
            // whether it records inheritance, and each is compared: the control reads equal.
            let reread = absent.clone();
            assert_eq!(reread, absent);
            let mut protected = absent.clone();
            protected.discretionary.protected = true;
            assert_ne!(protected, absent, "a protected absent list");
            let mut unrecorded = absent.clone();
            unrecorded.discretionary.records_inheritance = false;
            assert_ne!(
                unrecorded, absent,
                "an absent list that records no inheritance"
            );

            // Written the older way, neither list says which of its entries it inherited.
            let older = changed(&|access| {
                access.discretionary.records_inheritance = false;
                *entries(access) = vec![entry(EntryKind::Allow, 0, FILE_ALL_ACCESS)];
                access.system.records_inheritance = false;
                access.system.labels = vec![entry(EntryKind::Label, 0, 1)];
            });
            assert!(older.records_nothing_set_here(), "{older:?}");
            assert_ne!(older, control);
        }

        /// Reads a descriptor built from SDDL the way [`read_descriptor`] reads one the kernel
        /// wrote: self-relative, in a buffer aligned for it.
        fn built(sddl: &str) -> FileAccess {
            use windows_sys::Win32::Security::GetSecurityDescriptorLength;

            let built = BuiltDescriptor::parse(sddl).expect("a descriptor");
            // SAFETY: the descriptor is the self-relative one the conversion built, alive until
            // `built` is dropped.
            let length = usize::try_from(unsafe { GetSecurityDescriptorLength(built.0) })
                .expect("a descriptor's length");
            let mut buffer = vec![0_u64; length.div_ceil(8)];
            // SAFETY: the descriptor holds `length` bytes, the buffer at least as many, and the two
            // do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    built.0.cast::<u8>(),
                    buffer.as_mut_ptr().cast::<u8>(),
                    length,
                );
            }
            read_descriptor(&buffer).expect("the descriptor is read")
        }

        /// Where there is no list, the descriptor's control still says whether the list is
        /// protected and whether it records inheritance, and both are read from it: each case
        /// beside the control, which reads equal to itself.
        #[test]
        fn an_absent_lists_bits_are_read_from_the_descriptor() {
            let plain = built("O:SYD:NO_ACCESS_CONTROL");
            assert_eq!(built("O:SYD:NO_ACCESS_CONTROL"), plain, "the control");
            assert!(plain.discretionary.entries.is_none(), "{plain:?}");
            let recorded = built("O:SYD:AINO_ACCESS_CONTROL");
            assert!(recorded.discretionary.records_inheritance, "{recorded:?}");
            assert!(recorded.discretionary.entries.is_none(), "{recorded:?}");
            assert_ne!(recorded, plain);
            let protected = built("O:SYD:PNO_ACCESS_CONTROL");
            assert!(protected.discretionary.protected, "{protected:?}");
            assert_ne!(protected, plain);
        }

        /// The entry types this host evaluates, and the ones it names and refuses.
        #[test]
        fn only_allows_denies_and_labels_are_evaluated() {
            assert_eq!(entry_kind(0, false), Ok(EntryKind::Allow));
            assert_eq!(entry_kind(1, false), Ok(EntryKind::Deny));
            assert_eq!(entry_kind(0x11, true), Ok(EntryKind::Label));
            for (kind, named) in [
                (0x12, "a resource attribute"),
                (0x13, "a central access policy"),
                (0x14, "a process trust label"),
                (0x15, "an access filter"),
            ] {
                assert_eq!(entry_kind(kind, true), Err(named.to_owned()));
            }
            // A label in the discretionary list, an allow in the system list, and a callback,
            // an object and a compound entry anywhere.
            for (kind, system) in [(0x11, false), (0, true), (9, false), (5, false), (4, false)] {
                assert!(entry_kind(kind, system).is_err(), "{kind} in {system}");
            }
        }

        /// An account is written the way Windows writes one.
        #[test]
        fn an_account_is_written_as_windows_writes_it() {
            assert_eq!(format!("{:?}", system()), "S-1-5-18");
        }
    }
}

#[cfg(windows)]
pub use self::windows::{
    AccessListRefusal, FileAccess, check_access_list, check_ancestor_access_list,
    current_job_limit_flags, open_child, protect_with_owner_only_list,
};
/// For this crate's own tests of files a wider list would let another account reach, and of the
/// access reader.
#[cfg(all(windows, test))]
pub(crate) use self::windows::{create_file_with_descriptor, set_list_without_propagation};

/// Returns the current user's identifier.
#[cfg(unix)]
#[must_use]
pub fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// Returns the current user's identifier.
#[cfg(not(unix))]
#[must_use]
pub fn current_uid() -> u32 {
    0
}

/// Asks the platform whether an opened configuration file is this user's and reachable by no one
/// else, which is what makes it this host's configuration and not a file somebody left there.
///
/// It is asked of the handle the file was read through. On Unix that is the owner and the mode:
/// the file belongs to this user and grants nothing to the group or to others. On Windows there are
/// no mode bits, so it is the file's own access-control list, read from the handle: the file
/// belongs to an account this process could have created it as, and the list grants no account
/// that the machine does not already trust. The list need not be protected, as a descriptor's need
/// not: a file inherits the owner entry of the directory it was made in, and demanding protection
/// would refuse a file that is owner-only exactly because it inherited that entry.
///
/// # Errors
///
/// Returns why the file is not one to read.
#[cfg(unix)]
pub fn check_configuration_file(
    file: &std::fs::File,
) -> std::result::Result<(), kr_protocol::hostinfo::configuration::FileRefusal> {
    use std::os::unix::fs::MetadataExt as _;

    use kr_protocol::hostinfo::configuration::FileRefusal;

    let metadata = file
        .metadata()
        .map_err(|error| FileRefusal::Unreadable(error.to_string()))?;
    if metadata.uid() != current_uid() {
        return Err(FileRefusal::NotOwned);
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(FileRefusal::WiderThanOwnerOnly);
    }
    Ok(())
}

/// Asks the platform whether an opened configuration file is this user's and reachable by no one
/// else; see the Unix form.
///
/// # Errors
///
/// Returns why the file is not one to read.
#[cfg(windows)]
pub fn check_configuration_file(
    file: &std::fs::File,
) -> std::result::Result<(), kr_protocol::hostinfo::configuration::FileRefusal> {
    use std::os::windows::io::AsHandle as _;

    use kr_protocol::hostinfo::configuration::FileRefusal;

    match check_access_list(file.as_handle(), "the configuration file", false) {
        Ok(()) => Ok(()),
        Err(AccessListRefusal::Policy(detail)) => Err(FileRefusal::AccessList(detail)),
        Err(AccessListRefusal::Unreadable(detail)) => Err(FileRefusal::Unreadable(detail)),
    }
}

/// Asks the platform whether an opened configuration file is this user's; a platform with neither
/// modes nor access lists has nothing to ask.
///
/// # Errors
///
/// Never.
#[cfg(not(any(unix, windows)))]
pub fn check_configuration_file(
    _file: &std::fs::File,
) -> std::result::Result<(), kr_protocol::hostinfo::configuration::FileRefusal> {
    Ok(())
}

/// What the system records of the user this process runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswdEntry {
    /// The account's name.
    pub name: String,
    /// Its home directory, when the record names one.
    pub home: Option<String>,
    /// Its login shell, when the record names one.
    pub shell: Option<String>,
}

/// Reads the system's record of the user this process runs as.
///
/// The system answers from the account database its C library reads: the account file and, where
/// the system keeps a person's account elsewhere, the directory service. There is no record for an
/// account the system does not know, for one whose name is not text, and on a platform this does not
/// read an account database for.
#[cfg(unix)]
#[must_use]
pub fn passwd_entry() -> Option<PasswdEntry> {
    account::record_of(current_uid())
}

/// Reads the system's record of the user this process runs as.
#[cfg(not(unix))]
#[must_use]
pub fn passwd_entry() -> Option<PasswdEntry> {
    None
}

/// The system's account database, read through the C library.
///
/// The standard library has no interface to it. `getpwuid_r` is the C library's call for the
/// record of a user number and answers from every database the system keeps accounts in, which the
/// account file alone does not.
#[cfg(unix)]
mod account {
    #![expect(
        unsafe_code,
        reason = "the system's account database is read through `getpwuid_r`, which has no safe \
                  interface"
    )]

    use std::ffi::CStr;

    use super::PasswdEntry;

    /// The size a record is first read into, which is room for an ordinary one.
    const FIRST_BUFFER_BYTES: usize = 1024;

    /// The largest buffer this reads a record into. A record that does not fit it is taken to be no
    /// record, which bounds the retries.
    const LARGEST_BUFFER_BYTES: usize = 1 << 20;

    /// The system's record of the account with this number, or none when the system has none or
    /// its name is not text.
    pub(super) fn record_of(uid: u32) -> Option<PasswdEntry> {
        let mut size = FIRST_BUFFER_BYTES;
        loop {
            let mut buffer = vec![0 as libc::c_char; size];
            // SAFETY: `passwd` is a plain record of integers and pointers, all of which are valid
            // as zero.
            let mut record: libc::passwd = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: `record`, `buffer` and `found` are live locals of the types the call
            // declares, and the buffer's length is the one passed with it. On a success the call
            // points the record's strings into the buffer and `found` at the record, or leaves
            // `found` null where it has no such account.
            let status = unsafe {
                libc::getpwuid_r(
                    uid,
                    &raw mut record,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &raw mut found,
                )
            };
            match status {
                0 if found.is_null() => return None,
                0 => {
                    // SAFETY: the call succeeded, so the record's strings, where they are not null,
                    // are ended by a zero byte inside `buffer`, which lives to the end of this
                    // block and is not touched while they are read.
                    let (name, home, shell) = unsafe {
                        (
                            text(record.pw_name),
                            text(record.pw_dir),
                            text(record.pw_shell),
                        )
                    };
                    return Some(PasswdEntry {
                        name: name?,
                        home: home.filter(|home| !home.is_empty()),
                        shell: shell.filter(|shell| !shell.is_empty()),
                    });
                }
                libc::ERANGE if size < LARGEST_BUFFER_BYTES => size *= 2,
                libc::EINTR => {}
                _ => return None,
            }
        }
    }

    /// A record's string, when it has one that is text.
    ///
    /// # Safety
    ///
    /// `string` is null or points to a string ended by a zero byte that stays alive and unchanged
    /// for this call.
    unsafe fn text(string: *const libc::c_char) -> Option<String> {
        if string.is_null() {
            return None;
        }
        // SAFETY: the caller states that it is a string ended by a zero byte, and not null.
        unsafe { CStr::from_ptr(string) }
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

/// The home a session of this user starts with.
///
/// `given` is the home the login gave the process that is asking, which is the one when it is an
/// absolute path. A login that gave none, or one that is not absolute, leaves the shell with no
/// `HOME` or with a relative one, so the account's own home stands in, and a destination that has
/// no home to offer starts a session at its root.
#[must_use]
pub fn session_home(given: Option<&str>) -> String {
    given
        .filter(|home| home.starts_with('/'))
        .map(str::to_owned)
        .or_else(|| passwd_entry().and_then(|entry| entry.home))
        .filter(|home| home.starts_with('/'))
        .unwrap_or_else(|| "/".to_owned())
}

/// Reads the environment identity a runtime or state directory records.
///
/// Every directory this host creates for an environment carries the complete identity, because an
/// eight-character prefix is a directory name rather than a name that is unique. A directory whose
/// marker is missing or unreadable is not an environment.
///
/// # Errors
///
/// Returns an error when the marker is missing or does not hold an identity.
pub fn read_environment_marker(directory: &Path) -> Result<EnvironmentId> {
    let path = directory.join(ENVIRONMENT_MARKER);
    let bytes = read_owner_only_file(&path, MAX_ENVIRONMENT_ID_LEN)?.ok_or_else(|| {
        IpcError::IdentityUnavailable {
            what: "environment identity",
            detail: format!("{}: no marker", path.display()),
        }
    })?;
    let text = String::from_utf8(bytes).map_err(|_| IpcError::IdentityUnavailable {
        what: "environment identity",
        detail: format!("{}: the marker is not text", path.display()),
    })?;
    text.trim()
        .parse::<Uuid>()
        .map(EnvironmentId::new)
        .map_err(|error| IpcError::IdentityUnavailable {
            what: "environment identity",
            detail: format!("{}: {error}", path.display()),
        })
}

/// Reads an installation's recorded environment identity, when one exists.
///
/// # Errors
///
/// Returns an error when the file exists and cannot be read, or does not hold an identity.
fn read_environment_id(path: &Path) -> Result<Option<EnvironmentId>> {
    let Some(bytes) = read_owner_only_file(path, MAX_ENVIRONMENT_ID_LEN)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| IpcError::IdentityUnavailable {
        what: "environment identity",
        detail: format!("{}: the file is not text", path.display()),
    })?;
    text.trim()
        .parse::<Uuid>()
        .map(|value| Some(EnvironmentId::new(value)))
        .map_err(|error| IpcError::IdentityUnavailable {
            what: "environment identity",
            detail: format!("{}: {error}", path.display()),
        })
}

/// The largest recorded environment identity this host will read.
const MAX_ENVIRONMENT_ID_LEN: u64 = 128;

/// Returns where the time index of the output in `spool_directory` is, when the directory is where
/// [`EnvironmentPaths::session_spool`] puts one: `<state>/spool/<session>.log` has its index at
/// `<state>/output-times/<session>.sqlite`.
///
/// A spool anywhere else belongs to no environment, and its output has no index.
#[must_use]
pub fn output_times_beside(spool_directory: &Path) -> Option<PathBuf> {
    let session = spool_directory
        .file_name()?
        .to_str()?
        .strip_suffix(".log")?;
    let spool = spool_directory.parent()?;
    if spool.file_name()? != "spool" {
        return None;
    }
    Some(
        spool
            .parent()?
            .join("output-times")
            .join(format!("{session}.sqlite")),
    )
}

/// Opens the lock file at `path`, creating it owner-only when it is not there, without following a
/// link and without waiting for a writer, and checks that the handle it opened is a regular file.
///
/// A path inspected and then opened is two files whenever something replaces it between the calls: a
/// link planted at the name would have the open create its target, and a pipe would hold the open
/// for ever. The checks here are on the handle.
///
/// # Errors
///
/// Returns the failure to open it, or [`std::io::ErrorKind::InvalidInput`] when it is not a regular
/// file.
#[cfg(unix)]
pub fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};

    let file = std::fs::File::from(
        rustix::fs::open(
            path,
            OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(std::io::Error::from)?,
    );
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    Ok(file)
}

/// Opens the lock file at `path`, creating it when it is not there, without following a link, and
/// checks that the handle it opened is a regular file.
///
/// A symbolic link under the name is opened as the link itself and refused by its attributes, so
/// the open creates nothing at its target. A junction or a directory is not a file the open can
/// make, and fails.
///
/// # Errors
///
/// Returns the failure to open it, or [`std::io::ErrorKind::InvalidInput`] when it is a link or not
/// a regular file.
#[cfg(not(unix))]
pub fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !metadata.is_file() {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    Ok(file)
}

/// Reads a small file this user owns, without following a link or waiting for a writer.
///
/// A path check followed by a read checks one file and reads whatever the name points at by then.
/// One handle, checked and read, cannot be swapped underneath. The non-blocking open is what stops
/// a named pipe with the right name from holding a host's startup open indefinitely.
///
/// # Errors
///
/// Returns an error when the file exists but is not one this host wrote.
#[cfg(unix)]
pub fn read_owner_only_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    use std::io::Read as _;

    use rustix::fs::{Mode, OFlags};

    let file = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => std::fs::File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::MLINK) => {
            return Err(IpcError::UntrustedFile {
                path: path.to_path_buf(),
                reason: "this file must not be a symbolic link",
            });
        }
        Err(error) => return Err(IpcError::io("open", path, std::io::Error::from(error))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| IpcError::io("inspect", path, error))?;
    if !metadata.is_file() {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file must be a regular file",
        });
    }
    check_owner_only(path, &metadata)?;
    if metadata.len() > limit {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file is larger than anything this host writes here",
        });
    }
    let mut bytes = Vec::new();
    (&file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| IpcError::io("read", path, error))?;
    if bytes.len() as u64 > limit {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file is larger than anything this host writes here",
        });
    }
    Ok(Some(bytes))
}

/// Reads a small file this user owns, checking its access-control list from the handle it opened.
///
/// Windows has no mode bits, so the question the Unix reader asks of an owner and a mode is asked of
/// the file's list, read from the handle rather than from the name: it belongs to this user and
/// grants no account the machine does not already trust. A symbolic link or a junction under the
/// file's name is opened as the link itself and refused by its attributes, never followed. This is
/// what the descriptor reader does for a worker's descriptor; the environment identity is read here.
///
/// # Errors
///
/// Returns an error when the file exists but is not one this host wrote.
#[cfg(not(unix))]
pub fn read_owner_only_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::AsHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    // Opened without following a reparse point, so a link planted under this name opens as the link
    // and is refused below rather than sending this read wherever it points.
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(IpcError::io("open", path, error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| IpcError::io("inspect", path, error))?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file must not be a symbolic link or a junction",
        });
    }
    if !metadata.is_file() {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file must be a regular file",
        });
    }
    if metadata.len() > limit {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file is larger than anything this host writes here",
        });
    }
    match check_access_list(file.as_handle(), &path.display().to_string(), false) {
        Ok(()) => {}
        Err(AccessListRefusal::Policy(_)) => {
            return Err(IpcError::UntrustedFile {
                path: path.to_path_buf(),
                reason: "this file's access-control list grants an account this host does not trust",
            });
        }
        Err(AccessListRefusal::Unreadable(detail)) => {
            return Err(IpcError::io("inspect", path, std::io::Error::other(detail)));
        }
    }
    // Bounded by one byte more than the limit, so a file that grew between the check and the read is
    // refused rather than read.
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| IpcError::io("read", path, error))?;
    if bytes.len() as u64 > limit {
        return Err(IpcError::UntrustedFile {
            path: path.to_path_buf(),
            reason: "this file is larger than anything this host writes here",
        });
    }
    Ok(Some(bytes))
}

/// Writes a file owner-only, replacing any previous contents atomically.
///
/// The temporary file is created in the destination's own directory so the rename cannot cross a
/// filesystem boundary, and it carries the final access before it holds any content. On Unix that
/// is the mode `0600`. On Windows it is an access list that the call creating the file sets, never
/// the list the directory passes down: the account that writes owns the file, the list is
/// protected, and it names that account, the local system and the administrators group. The list is
/// read back from the new file before the first byte is written. The write fails when the list is
/// missing or not protected, names an account the reader refuses, or has an owner this account
/// could not make, and the removal of the file is then tried; the list is not compared with the one
/// asked for. The rename keeps the list, so the published file does not depend on its directory.
/// On Windows the rename is tried
/// again while another program holds the file it replaces or the new one, as
/// [`kr_flush::retry_while_held`] says; nothing about the destination is checked before it, so
/// there is nothing to check again.
///
/// # Errors
///
/// Returns an error when the file cannot be written or renamed into place, and on Windows when the
/// read back refuses the list of the new file.
pub fn write_owner_only_file(path: &Path, contents: &[u8]) -> Result<()> {
    replace_through_temporary(path, contents, make_owner_only, unnamed_temporary(path))
}

/// Writes a file as [`write_owner_only_file`] writes it, through a temporary file that carries the
/// file's own name: `.<name>.<identifier>.tmp`, beside the file.
///
/// A stop between the flush and the rename leaves the temporary file, with the whole of what was
/// being written in it. The name says whose it is, so [`remove_named_temporaries`] finds what a
/// stop left without touching the temporary file of any other writer in the directory.
///
/// # Errors
///
/// Returns the errors that [`write_owner_only_file`] returns.
pub fn write_owner_only_file_with_named_temporary(path: &Path, contents: &[u8]) -> Result<()> {
    replace_through_temporary(path, contents, make_owner_only, named_temporary(path))
}

/// Removes the temporary files that [`write_owner_only_file_with_named_temporary`] left beside
/// `path`, and no other file: a name is the file's own only where it is `.<name>.<identifier>.tmp`
/// and the identifier is a lower-case hyphenated UUID, as [`crate::new_uuid`] prints it. A
/// directory that is not there has none.
///
/// The caller is the file's only writer, and calls this where no write of the file is under way: a
/// write that is under way owns its temporary file, and this removes it.
///
/// # Errors
///
/// Returns the first failure to read the directory or to remove a file. The other files that match
/// are still removed.
pub fn remove_named_temporaries(path: &Path) -> std::io::Result<()> {
    let prefix = format!(".{}.", file_name_text(path));
    let entries = match std::fs::read_dir(directory_of(path)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut refused = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                refused.get_or_insert(error);
                continue;
            }
        };
        let name = entry.file_name();
        let named = name
            .to_str()
            .is_some_and(|name| is_named_temporary(name, &prefix));
        let removable = entry.file_type().is_ok_and(|kind| !kind.is_dir());
        if named && removable {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
        }
    }
    refused.map_or(Ok(()), Err)
}

/// Whether `name` is `prefix`, an identifier in the form [`crate::new_uuid`] prints, and `.tmp`:
/// exactly the names [`named_temporary`] makes.
fn is_named_temporary(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|identifier| {
            identifier
                .parse::<kr_protocol::scalars::Uuid>()
                .is_ok_and(|parsed| parsed.to_string() == identifier)
        })
}

/// The directory a file's temporary file is made in: the file's own.
fn directory_of(path: &Path) -> &Path {
    path.parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// The file's name as text, for the name of its temporary file.
fn file_name_text(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().map_or(
        std::borrow::Cow::Borrowed(""),
        std::ffi::OsStr::to_string_lossy,
    )
}

/// A name for a new temporary file beside `path`, which says nothing of `path`.
fn unnamed_temporary(path: &Path) -> PathBuf {
    directory_of(path).join(format!(".{}.tmp", crate::new_uuid()))
}

/// A name for a new temporary file beside `path` that carries the name of `path`.
fn named_temporary(path: &Path) -> PathBuf {
    directory_of(path).join(format!(
        ".{}.{}.tmp",
        file_name_text(path),
        crate::new_uuid()
    ))
}

/// Writes a file that is private by its mode where there are modes, and that takes its
/// directory's access on Windows, replacing any previous contents atomically.
///
/// This is for a file that the person named a place for and hands to somebody: the place is theirs
/// to choose, and what they choose decides who can reach the file, as it does for a file any other
/// program makes there. The mode is `0600` on Unix. On Windows the file takes the access list of
/// the directory it is made in, and no list is set on it or read back from it, so a volume that
/// keeps no lists holds it as it holds any other file. The file is written and renamed into place
/// as [`write_owner_only_file`] writes its file; no list is read back, so none is refused.
///
/// # Errors
///
/// Returns an error when the file cannot be written or renamed into place.
pub fn write_file_in_directory_access(path: &Path, contents: &[u8]) -> Result<()> {
    replace_through_temporary(
        path,
        contents,
        make_in_directory_access,
        unnamed_temporary(path),
    )
}

/// How a new file is made: open for writing, at a name that is not there yet.
type MakeFile = fn(&Path) -> Result<std::fs::File>;

/// Makes a new file that no account but its owner and the machine's own can reach, and says why it
/// could not: by its mode on Unix, and on Windows by an access list made with the file and read
/// back before the first byte is written.
fn make_owner_only(path: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    {
        make_by_mode(path)
    }
    #[cfg(not(unix))]
    {
        windows::create_owner_only_file(path)
    }
}

/// Makes a new file that is private by its mode where there are modes, and takes the access of
/// its directory on Windows.
fn make_in_directory_access(path: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    {
        make_by_mode(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| IpcError::io("create", path, error))
    }
}

/// Makes a new file with the owner's mode from the first moment it exists.
#[cfg(unix)]
fn make_by_mode(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_ONLY_FILE_MODE)
        .open(path)
        .map_err(|error| IpcError::io("create", path, error))
}

/// The replacement of a file by a new one made beside it, made by `make` at the name `temporary`.
fn replace_through_temporary(
    path: &Path,
    contents: &[u8],
    make: MakeFile,
    temporary: PathBuf,
) -> Result<()> {
    use std::io::Write as _;

    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = make(&temporary)?;
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| IpcError::io("write", &temporary, error));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    drop(file);
    if let Err(error) = kr_flush::retry_while_held(|| std::fs::rename(&temporary, path)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(IpcError::io("publish", path, error));
    }
    // The file's own contents are on disk, but the rename that gave it its name is a change to the
    // directory. Without this a crash can leave the name missing while the data is safe.
    sync_directory(directory)
}

/// Writes a file owner-only, failing when it already exists.
///
/// This is the publication a racing caller must lose rather than win. `rename` always replaces, so
/// it cannot answer "who got there first"; a publication that never replaces can.
///
/// The file carries the access that [`write_owner_only_file`] gives its file, from the first moment
/// it exists, on each system.
///
/// The file is given its name by [`kr_flush::publish_without_replacing`], tried again while another
/// program holds it, as [`kr_flush::retry_while_held`] says: a rename that does not replace on
/// Windows and on Android, and a link elsewhere. A file given its name by a link on Windows can be
/// held by the system, where a scanner reads it, for a minute and more, and whoever later replaces
/// or removes it is refused all that time; on Android the security policy refuses a link in an
/// application's own directory.
///
/// # Errors
///
/// Returns [`IpcError::Io`] with [`std::io::ErrorKind::AlreadyExists`] when the file is present,
/// and any other failure of the write.
pub fn create_new_owner_only_file(path: &Path, contents: &[u8]) -> Result<()> {
    create_new_through_temporary(path, contents, make_owner_only)
}

/// Writes a file that is private by its mode where there are modes and takes its directory's access
/// on Windows, failing when it already exists.
///
/// This is for a file that the person named a place for and hands to somebody, as
/// [`write_file_in_directory_access`] says: the mode is `0600` on Unix, and on Windows the file
/// takes the access list of the directory it is made in, with no list set on it or read back from
/// it, so a volume that keeps no lists holds it as it holds any other file. The file is published
/// as [`create_new_owner_only_file`] publishes its file; no list is read back, so none is refused.
///
/// # Errors
///
/// Returns [`IpcError::Io`] with [`std::io::ErrorKind::AlreadyExists`] when the file is present,
/// and any other failure of the write.
pub fn create_new_file_in_directory_access(path: &Path, contents: &[u8]) -> Result<()> {
    create_new_through_temporary(path, contents, make_in_directory_access)
}

/// The publication of a new file made beside its name by `make`, under a name that is not taken.
fn create_new_through_temporary(path: &Path, contents: &[u8], make: MakeFile) -> Result<()> {
    use std::io::Write as _;

    // The contents are complete and on disk before the name exists. Creating the file at its final
    // name and writing afterwards would let a reader open it in the window where it is empty, and
    // would leave an empty file behind after a crash: for the environment identity that is the
    // difference between reading an identity and reading nothing at all.
    //
    // A publication that never replaces gives it the name, so it answers "who got there first" as
    // well as making the publication atomic.
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let temporary = unnamed_temporary(path);
    let mut file = make(&temporary)?;
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| IpcError::io("write", &temporary, error));
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    #[cfg(test)]
    tests::BEFORE_PUBLISHING.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(&temporary);
        }
    });
    let published =
        kr_flush::retry_while_held(|| kr_flush::publish_without_replacing(&temporary, path))
            .map_err(|error| IpcError::io("publish", path, error));
    // Where the name was given by a link, or not at all, the temporary name goes.
    let _ = std::fs::remove_file(&temporary);
    published?;
    sync_directory(directory)
}

/// Flushes the directory a file was just published in, so the name survives a crash.
///
/// A failure here is reported, not swallowed. The caller has been told its file is published; if
/// the directory entry never reached the disk that claim is wrong, and the caller is the only one
/// that can decide what to do about it.
fn sync_directory(directory: &Path) -> Result<()> {
    flush_directory(directory, NameKind::File)
        .map_err(|error| IpcError::io("flush", directory, error))
}

/// How many links the walk over a path follows before it gives up.
///
/// A backstop rather than the rule. Every kernel this runs on applies a limit of its own, usually
/// lower than this, and refuses to open through a longer chain before the walk ever sees it. What
/// this is for is the walk itself: a bound it holds to whatever the filesystem underneath it does.
pub const MAX_PATH_LINKS: usize = 40;

/// Flushes the directory entry of every name a directory's path is made of, and the directory
/// itself.
///
/// A path is a chain of names, and losing any one of them leaves a store nothing reaches.
/// Creating the levels a caller was missing is not enough: another opener may have created one a
/// moment ago and not yet flushed it. The chain is also not only the components a caller spelled.
/// A link is a name in a directory, it leads somewhere, and the rest of the path continues from
/// there, so this resolves the path the way the kernel does, one component at a time, flushing the
/// directory each name lives in and continuing from a link's target when it meets a symbolic link
/// or a junction. Following each link once is what makes [`MAX_PATH_LINKS`] the same kind of bound
/// the kernel applies rather than a count of repeated work.
///
/// A failure is reported: a caller that cannot open the directories its own path is made of cannot
/// establish that the path survives a crash. One failure is not, and [`kr_flush::may_pass_over`]
/// says which: the failure to flush a directory on the way that the system keeps this process out
/// of, as the system's own directories above an application's are on Windows, on Android and on an
/// iPhone. The directory at the end of the path is not asked: that is where the caller adds its
/// files, and a failure there is always reported.
///
/// # Errors
///
/// Returns the operating system's error when a directory on the path cannot be inspected or
/// flushed, and an error when the path follows more than [`MAX_PATH_LINKS`] links.
pub fn flush_path_names(directory: &Path) -> std::io::Result<()> {
    let resolved = walk_path_names(directory, &|holder| {
        flush_directory(holder, NameKind::Directory)
    })?;
    flush_directory(&resolved, NameKind::File)
}

/// The walk behind [`flush_path_names`]: flushes the directory each name on the path lives in with
/// `flush_holder`, and returns the directory the path resolves to.
fn walk_path_names(
    directory: &Path,
    flush_holder: &dyn Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    use std::collections::VecDeque;
    use std::path::Component;

    /// One component of a path, owned, so a link's target can be spliced into the walk.
    enum Part {
        /// The root a path starts from, and on Windows its drive or share, which is nobody's name.
        Root(std::ffi::OsString),
        /// `.`, which names nothing.
        Current,
        /// `..`, which leaves the directory reached so far.
        Parent,
        /// A name in the directory reached so far.
        Name(std::ffi::OsString),
    }

    fn parts(path: &Path) -> Vec<Part> {
        path.components()
            .map(|component| match component {
                Component::Prefix(_) | Component::RootDir => {
                    Part::Root(component.as_os_str().to_os_string())
                }
                Component::CurDir => Part::Current,
                Component::ParentDir => Part::Parent,
                Component::Normal(name) => Part::Name(name.to_os_string()),
            })
            .collect()
    }

    // An absolute path keeps its `..` components on Unix, where they are resolved against the
    // directory actually reached, and loses them on Windows, whose own path rules resolve them
    // against the spelling before the filesystem sees the path.
    let mut remaining: VecDeque<Part> = parts(&std::path::absolute(directory)?).into();
    let mut resolved = PathBuf::new();
    let mut flushed: Vec<PathBuf> = Vec::new();
    let mut followed = 0_usize;

    while let Some(part) = remaining.pop_front() {
        let name = match part {
            Part::Root(root) => {
                resolved.push(root);
                continue;
            }
            Part::Current => continue,
            Part::Parent => {
                resolved.pop();
                continue;
            }
            Part::Name(name) => name,
        };
        // The directory this name lives in, which is what holds it.
        let holder = resolved.clone();
        if !flushed.contains(&holder) {
            match flush_holder(&holder) {
                Err(error) if !kr_flush::may_pass_over(&holder, &error) => return Err(error),
                Err(_) | Ok(()) => {}
            }
            flushed.push(holder.clone());
        }
        resolved.push(&name);
        // A failure here is reported rather than skipped. It can be the filesystem refusing to say,
        // or a name something removed while this walk was going through it; either way, what the
        // walk cannot see it cannot make durable.
        if !std::fs::symlink_metadata(&resolved)?
            .file_type()
            .is_symlink()
        {
            continue;
        }
        followed += 1;
        if followed > MAX_PATH_LINKS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} follows more than {MAX_PATH_LINKS} links",
                    directory.display()
                ),
            ));
        }
        // The rest of the path continues from the target, read the way the link names it: an
        // absolute one starts again at its own root, one that starts at the root of a drive starts
        // at the root of the link's drive, and a relative one continues from the directory the link
        // lives in.
        let target = holder.join(std::fs::read_link(&resolved)?);
        resolved = PathBuf::new();
        for part in parts(&target).into_iter().rev() {
            remaining.push_front(part);
        }
    }
    Ok(resolved)
}

/// A system variable's value as a path: the value when it is an absolute path, and nothing when the
/// variable is not set, is empty, or holds a path that begins in whatever directory a command runs
/// in.
///
/// This is the rule of the desktop base-directory standard for its variables, applied to every
/// variable that names a directory this installation builds a folder from: a path joined to an
/// empty or a relative value would lie below the current directory, where a second terminal in
/// another directory would not find it.
#[must_use]
pub fn absolute_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

#[cfg(target_os = "macos")]
fn default_runtime_root() -> Result<PathBuf> {
    Ok(runtime_root_in_temporary(
        std::env::var_os("TMPDIR"),
        current_uid(),
    ))
}

/// Where this installation keeps its runtime files on macOS: below the user's temporary directory,
/// `temporary`, where it names one, and else in a directory of this user's own below `/tmp`.
#[cfg(any(target_os = "macos", test))]
fn runtime_root_in_temporary(temporary: Option<std::ffi::OsString>, uid: u32) -> PathBuf {
    // macOS gives each user a private, mode 0700 temporary directory. It is short, which matters
    // for a socket address, and it is per-user, which is what the endpoints need.
    absolute_path(temporary).map_or_else(
        || PathBuf::from(format!("/tmp/kalareach-{uid}")),
        |temporary| temporary.join("kalareach"),
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_runtime_root() -> Result<PathBuf> {
    let shared: Vec<&Path> = SHARED_BETWEEN_DISTRIBUTIONS
        .iter()
        .map(|mount| Path::new(*mount))
        .collect();
    runtime_root_in(std::env::var_os("XDG_RUNTIME_DIR"), &shared, home_directory)
}

/// The mounts a WSL machine shares between every distribution that runs on it: the graphical
/// service's, where it sets `XDG_RUNTIME_DIR`, and the one the platform keeps its own files in.
///
/// Each is one directory of the virtual machine, not one of the distribution: another distribution
/// can open what is written there.
#[cfg(all(unix, not(target_os = "macos")))]
const SHARED_BETWEEN_DISTRIBUTIONS: [&str; 2] = ["/mnt/wslg", "/mnt/wsl"];

/// Where this installation keeps its runtime files on Linux.
///
/// The user's runtime directory, `runtime_dir`, is used when it names one and the directory is the
/// distribution's own; an empty value and a relative path name none. A directory in one of the
/// `shared` mounts is not the distribution's own: the control socket and every worker's socket
/// would be reachable from each other distribution on the machine, and a distribution is a separate
/// environment. The home directory is the distribution's own, so the runtime files go below it, as
/// they do where no runtime directory is named.
///
/// # Errors
///
/// Returns [`IpcError::IdentityUnavailable`] when the home directory is needed and is not known.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn runtime_root_in(
    runtime_dir: Option<std::ffi::OsString>,
    shared: &[&Path],
    home: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    if let Some(directory) = absolute_path(runtime_dir)
        && !is_shared(&directory, shared)
    {
        return Ok(directory.join("kalareach"));
    }
    Ok(home()?.join(".cache").join("kalareach").join("run"))
}

/// Refuses a runtime root, once it is made, that lies in storage every distribution of a machine
/// shares.
///
/// The root was judged by its name before it existed. A link put where its parent was to be made
/// between that and the making moves it, and the directories made through the link are in the
/// shared mount. So where it really lies is judged again, as made.
///
/// # Errors
///
/// Returns an error naming the root when it is in a shared mount.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
fn refuse_shared_root(root: &Path, shared: &[&Path]) -> Result<()> {
    if is_shared(root, shared) {
        return Err(IpcError::io(
            "create",
            root,
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the runtime directory is in storage shared between distributions, where every \
                 other distribution could open its sockets",
            ),
        ));
    }
    Ok(())
}

/// Whether `path` is, or may be taken to be, in storage that every distribution of a machine shares.
///
/// A path that goes through a shared mount by its own name is shared. Otherwise it is where the path
/// really lies that decides: the deepest part of it that exists is resolved
/// through its links, what does not exist yet is taken by name from there, and the result is in a
/// shared mount if it is inside one by name, or if it is on the same filesystem as one that is a
/// mount of its own, which is how a bind mount of a shared directory is told from a directory that
/// is not. A path whose missing part holds a parent component cannot be said to lie anywhere, and
/// is taken to be shared: the runtime files then go below the home directory, which is always
/// safe.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_shared(path: &Path, shared: &[&Path]) -> bool {
    // The path as it was given is what is bound and connected to. Where it goes through a shared
    // mount it is shared, even if a link there leads out of it now: another distribution can point
    // that link elsewhere later, and clients follow it again each time they connect.
    if let Ok(given) = std::path::absolute(path)
        && shared.iter().any(|mount| given.starts_with(mount))
    {
        return true;
    }
    let Some((existing, lies)) = where_it_lies(path) else {
        return true;
    };
    shared.iter().any(|mount| {
        // A mount this machine does not have is named where it would be.
        let named = where_it_lies(mount).map_or_else(|| mount.to_path_buf(), |(_, lies)| lies);
        lies.starts_with(&named) || on_that_mount(&existing, &named)
    })
}

/// Where `path` really lies: the deepest part of it that exists, resolved through its links, and
/// the whole of it with what does not exist yet taken by name from there.
///
/// None for a path that cannot be said to lie anywhere: one with no existing ancestor, or one whose
/// missing part holds a parent component, which leads somewhere only once what it climbs out of is
/// made.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn where_it_lies(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let path = std::path::absolute(path).ok()?;
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    let resolved = loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            break real;
        }
        let (name, parent) = (existing.file_name()?, existing.parent()?);
        missing.push(name.to_owned());
        existing = parent;
    };
    if !missing.is_empty()
        && path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    let mut lies = resolved.clone();
    lies.extend(missing.iter().rev());
    Some((resolved, lies))
}

/// Whether `directory` is on the filesystem that `mount` is a mount of its own of.
#[cfg(all(unix, any(all(unix, not(target_os = "macos")), test)))]
fn on_that_mount(directory: &Path, mount: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let device = |path: &Path| std::fs::metadata(path).ok().map(|found| found.dev());
    let (Some(held), Some(of_the_mount), Some(above)) = (
        device(directory),
        device(mount),
        mount.parent().and_then(device),
    ) else {
        return false;
    };
    is_that_mount(held, of_the_mount, above)
}

/// Whether a path on device `held` is on the mount whose own device is `of_the_mount`, which has to
/// differ from the device of the directory it is mounted in, `above`: a directory that is no mount
/// shares its device with all that lies beside it.
#[cfg(all(unix, any(all(unix, not(target_os = "macos")), test)))]
const fn is_that_mount(held: u64, of_the_mount: u64, above: u64) -> bool {
    of_the_mount != above && held == of_the_mount
}

#[cfg(all(not(unix), test))]
fn on_that_mount(_directory: &Path, _mount: &Path) -> bool {
    false
}

/// Whether `path` lies inside `root` by its own name, with nothing in it that leads out again.
#[cfg(any(windows, test))]
fn lies_inside_by_name(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && !path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}

/// Whether `real`, the final path of a directory with every link in the way followed, lies inside
/// the final path of the default runtime root, `%LOCALAPPDATA%\KalaReach\run`.
///
/// A runtime directory is given to a worker as an argument, whatever chose it, so this reads where
/// the directory really is and not what it was called by: a directory called by a name below the
/// default root that a junction leads out of it is elsewhere, and is not inside. A default root that
/// does not exist has no final path, and nothing is inside it.
#[cfg(windows)]
#[must_use]
pub fn lies_inside_the_default_runtime_root(real: &Path) -> bool {
    default_runtime_root()
        .ok()
        .and_then(|root| std::fs::canonicalize(root).ok())
        .is_some_and(|root| lies_inside_by_name(&root, real))
}

#[cfg(windows)]
fn default_runtime_root() -> Result<PathBuf> {
    runtime_root_in_profile(std::env::var_os("LOCALAPPDATA"))
}

/// Where this installation keeps its runtime files on Windows: below the user's local application
/// data folder, `profile`.
///
/// # Errors
///
/// Returns [`IpcError::IdentityUnavailable`] when the folder is not known.
#[cfg(windows)]
fn runtime_root_in_profile(profile: Option<std::ffi::OsString>) -> Result<PathBuf> {
    Ok(local_profile(profile, "runtime directory")?
        .join("KalaReach")
        .join("run"))
}

/// The user's local application data folder, `profile`, where it is an absolute path, and else the
/// error that names `what` as the directory that cannot be placed.
#[cfg(windows)]
fn local_profile(profile: Option<std::ffi::OsString>, what: &'static str) -> Result<PathBuf> {
    absolute_path(profile).ok_or_else(|| IpcError::IdentityUnavailable {
        what,
        detail: "LOCALAPPDATA is not set".to_owned(),
    })
}

#[cfg(target_os = "macos")]
fn default_state_root() -> Result<PathBuf> {
    Ok(home_directory()?
        .join("Library")
        .join("Application Support")
        .join("KalaReach"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_state_root() -> Result<PathBuf> {
    state_root_in(std::env::var_os("XDG_STATE_HOME"), home_directory)
}

/// Where this installation keeps its state on Linux: below the user's state directory,
/// `state_home`, where it names one, and else below the home directory.
///
/// # Errors
///
/// Returns [`IpcError::IdentityUnavailable`] when the home directory is needed and is not known.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn state_root_in(
    state_home: Option<std::ffi::OsString>,
    home: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    if let Some(directory) = absolute_path(state_home) {
        return Ok(directory.join("kalareach"));
    }
    Ok(home()?.join(".local").join("state").join("kalareach"))
}

#[cfg(windows)]
fn default_state_root() -> Result<PathBuf> {
    state_root_in_profile(std::env::var_os("LOCALAPPDATA"))
}

/// Where this installation keeps its state on Windows: below the user's local application data
/// folder, `profile`.
///
/// # Errors
///
/// Returns [`IpcError::IdentityUnavailable`] when the folder is not known.
#[cfg(windows)]
fn state_root_in_profile(profile: Option<std::ffi::OsString>) -> Result<PathBuf> {
    Ok(local_profile(profile, "state directory")?.join("KalaReach"))
}

#[cfg(unix)]
fn home_directory() -> Result<PathBuf> {
    home_in(std::env::var_os("HOME"))
}

/// The home directory `home` names, where it is an absolute path.
///
/// # Errors
///
/// Returns [`IpcError::IdentityUnavailable`] when it is not.
#[cfg(any(unix, test))]
fn home_in(home: Option<std::ffi::OsString>) -> Result<PathBuf> {
    absolute_path(home).ok_or_else(|| IpcError::IdentityUnavailable {
        what: "home directory",
        detail: "HOME is not set".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    /// KR-REQ-12.07: a runtime directory is in the default root by its name only when nothing in
    /// it leads out of the root again.
    #[test]
    fn a_path_lies_inside_a_root_by_its_name_only_when_nothing_leads_out() {
        use super::lies_inside_by_name;
        use std::path::Path;
        let root = Path::new("/a/b/run");
        assert!(lies_inside_by_name(root, Path::new("/a/b/run")));
        assert!(lies_inside_by_name(root, Path::new("/a/b/run/env/x")));
        assert!(!lies_inside_by_name(root, Path::new("/a/b/run/../../x")));
        assert!(!lies_inside_by_name(root, Path::new("/a/b/run2")));
        assert!(!lies_inside_by_name(root, Path::new("/a/b")));
    }

    use super::*;

    /// What a test does with a new file's temporary name before the file is published.
    type PublicationHook = Box<dyn FnMut(&Path)>;

    std::thread_local! {
        /// Called with a new file's temporary name once it is written, before it is given the
        /// name it is published under, on the thread of the test that set it.
        pub(super) static BEFORE_PUBLISHING: std::cell::RefCell<Option<PublicationHook>> =
            std::cell::RefCell::new(None);

        /// Called with a new file's name at the first moment the file exists, while the call that
        /// made it has just returned, on the thread of the test that set it. Only Windows makes a
        /// file with an access list of its own, and only there is the moment of any use.
        #[cfg(windows)]
        pub(super) static AFTER_CREATING: std::cell::RefCell<Option<PublicationHook>> =
            std::cell::RefCell::new(None);

        /// The descriptor an owner-only writer makes its new files with in place of its own, on the
        /// thread of the test that set it.
        #[cfg(windows)]
        pub(super) static DESCRIPTOR: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Opens `file` with a handle that shares reading and writing but not its deletion, as a
    /// program that reads each file as it is written holds it.
    #[cfg(windows)]
    fn hold(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(file)
            .expect("the file is held")
    }

    /// Counts the renames refused as held on this thread while the guard stands, and lets go of
    /// what `holding` holds at the first of them, so the rename made again finds the file free.
    #[cfg(windows)]
    fn let_go_at_the_first_refusal(
        holding: std::rc::Rc<std::cell::RefCell<Option<std::fs::File>>>,
    ) -> (
        std::rc::Rc<std::cell::Cell<u32>>,
        kr_flush::testing::AfterHeldRefusal,
    ) {
        let refusals = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&refusals);
        let hook = kr_flush::testing::after_held_refusal(move || {
            counted.set(counted.get() + 1);
            drop(holding.borrow_mut().take());
        });
        (refusals, hook)
    }

    /// The names a directory holds, sorted.
    #[cfg(windows)]
    fn names_in(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("the directory is read")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// On Windows a new file that another program holds without sharing its deletion as it is
    /// published, as a scanner holds a file it has just seen written, is given its name once that
    /// program lets go, and ends with that one name. No second name is left that would keep the
    /// file, and meet the same hold, after its own name is replaced or removed.
    #[cfg(windows)]
    #[test]
    fn a_new_file_held_as_it_is_published_ends_with_its_one_name() {
        let root = temporary_root("held-publication");
        let target = root.join("identity");
        let holding = std::rc::Rc::new(std::cell::RefCell::new(None));
        let held = std::rc::Rc::clone(&holding);
        BEFORE_PUBLISHING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |temporary: &Path| {
                *held.borrow_mut() = Some(hold(temporary));
            }));
        });
        let (refusals, guard) = let_go_at_the_first_refusal(std::rc::Rc::clone(&holding));
        let published = create_new_owner_only_file(&target, b"published");
        drop(guard);
        BEFORE_PUBLISHING.with(|hook| *hook.borrow_mut() = None);
        drop(holding.borrow_mut().take());
        published.expect("the file is published once it is let go");
        assert_eq!(
            refusals.get(),
            1,
            "refused once while the new file was held, and given its name once it was let go"
        );
        assert_eq!(std::fs::read(&target).expect("reads"), b"published");
        assert_eq!(names_in(&root), vec!["identity".to_owned()], "one name");
        std::fs::remove_file(&target).expect("the published name is removed");
        assert_eq!(
            names_in(&root),
            Vec::<String>::new(),
            "and no other name keeps the file"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// On Windows a file that another program holds without sharing its deletion, as a scanner
    /// holds a file it has just seen written, is replaced once that program lets go, and nothing is
    /// left beside it.
    #[cfg(windows)]
    #[test]
    fn a_file_held_for_a_moment_is_replaced_once_it_is_let_go() {
        let root = temporary_root("held-replacement");
        let target = root.join("descriptor.kr");
        write_owner_only_file(&target, b"first").expect("writes");
        let holding = std::rc::Rc::new(std::cell::RefCell::new(Some(hold(&target))));
        let (refusals, guard) = let_go_at_the_first_refusal(std::rc::Rc::clone(&holding));
        let replaced = write_owner_only_file(&target, b"second");
        drop(guard);
        drop(holding.borrow_mut().take());
        replaced.expect("replaced once it is let go");
        assert_eq!(refusals.get(), 1, "refused once while it was held");
        assert_eq!(std::fs::read(&target).expect("reads"), b"second");
        assert_eq!(names_in(&root), vec!["descriptor.kr".to_owned()]);
        std::fs::remove_dir_all(&root).ok();
    }

    fn temporary_root(name: &str) -> PathBuf {
        let suffix = crate::new_uuid().to_string();
        let base = std::env::temp_dir().join(format!("kr-{name}-{}", &suffix[..6]));
        create_private_tree(&base, &base).expect("temporary directory");
        base
    }

    fn home() -> Result<PathBuf> {
        Ok(PathBuf::from("/home/kala"))
    }

    fn no_home() -> Result<PathBuf> {
        panic!(
            "the home directory is not needed where the runtime directory is the distribution's own"
        )
    }

    /// The root a runtime directory named `named` gives, with the shared mounts `shared`.
    fn root_for(named: &Path, shared: &[&Path]) -> PathBuf {
        runtime_root_in(Some(named.into()), shared, home).expect("a root")
    }

    const BELOW_HOME: &str = "/home/kala/.cache/kalareach/run";

    /// A WSL machine's graphical service sets the runtime directory inside a mount that every
    /// distribution on the machine shares, so the runtime files go below the home directory
    /// instead: one environment's sockets are never reachable from another.
    #[test]
    fn a_runtime_directory_inside_the_shared_mount_is_not_the_runtime_root() {
        let root = temporary_root("shared-runtime");
        let shared = root.join("wslg");
        std::fs::create_dir_all(shared.join("runtime-dir")).expect("the shared mount");
        for named in [shared.join("runtime-dir"), shared.clone()] {
            assert_eq!(
                root_for(&named, &[&shared]),
                PathBuf::from(BELOW_HOME),
                "{} is shared",
                named.display()
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Both of the platform's shared mounts are refused, and a name that only begins like one is
    /// not.
    #[test]
    fn each_of_the_shared_mounts_is_refused_and_a_name_like_one_is_not() {
        let root = temporary_root("two-mounts");
        let (graphical, platform) = (root.join("wslg"), root.join("wsl"));
        let alike = root.join("wslx");
        for directory in [&graphical, &platform, &alike] {
            std::fs::create_dir_all(directory.join("run")).expect("a directory");
        }
        let shared = [graphical.as_path(), platform.as_path()];
        for refused in [graphical.join("run"), platform.join("run")] {
            assert_eq!(root_for(&refused, &shared), PathBuf::from(BELOW_HOME));
        }
        assert_eq!(
            root_for(&alike.join("run"), &shared),
            alike.join("run").join("kalareach")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A directory that is not named inside the shared mount but resolves into it is as shared as
    /// the one that is: a link to it, including one that leads a directory that does not exist yet
    /// into it, because the directory the product makes there is made in the shared mount.
    #[cfg(unix)]
    #[test]
    fn a_runtime_directory_that_resolves_into_the_shared_mount_is_not_the_runtime_root() {
        let root = temporary_root("linked-runtime");
        let shared = root.join("wslg");
        std::fs::create_dir_all(shared.join("runtime-dir")).expect("the shared mount");
        let linked = root.join("user-1000");
        std::os::unix::fs::symlink(shared.join("runtime-dir"), &linked).expect("a link");
        assert_eq!(root_for(&linked, &[&shared]), PathBuf::from(BELOW_HOME));
        // The directory is not there yet, and the link it would be made through is.
        assert_eq!(
            root_for(&linked.join("not-yet"), &[&shared]),
            PathBuf::from(BELOW_HOME),
            "a directory below a link into the shared mount, not made yet"
        );
        assert_eq!(
            root_for(&linked.join("not").join("yet"), &[&shared]),
            PathBuf::from(BELOW_HOME),
            "and one several levels below it"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The path as it was given is what is bound and connected to, so a path that goes through the
    /// shared mount is shared even where a link there leads out of it: another distribution can
    /// point that link elsewhere after the path was judged, and this one's clients follow it again
    /// each time they connect.
    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_in_the_shared_mount_is_shared_though_the_link_leads_out_of_it() {
        let root = temporary_root("link-in-shared");
        let shared = root.join("wslg");
        let own = root.join("own");
        std::fs::create_dir_all(&shared).expect("the shared mount");
        std::fs::create_dir_all(&own).expect("the distribution's own directory");
        std::os::unix::fs::symlink(&own, shared.join("user-1000")).expect("a link");
        let given = shared.join("user-1000");
        assert_eq!(root_for(&given, &[&shared]), PathBuf::from(BELOW_HOME));
        let made = given.join("kalareach");
        std::fs::create_dir_all(&made).expect("the root, made through the link");
        assert!(
            refuse_shared_root(&made, &[&shared]).is_err(),
            "the root as given is in the shared mount"
        );
        // The control: the same directory reached by its own name is the distribution's.
        assert_eq!(root_for(&own, &[&shared]), own.join("kalareach"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A link put where the runtime directory's parent is to be made, after the name was judged,
    /// moves the root into the shared mount: nothing judged where the directories were made. The
    /// root as made is judged again, and a root that is in the shared mount is refused.
    #[cfg(unix)]
    #[test]
    fn a_link_made_after_the_runtime_directory_was_judged_does_not_put_the_root_in_the_shared_mount()
     {
        let root = temporary_root("late-link");
        let shared = root.join("wslg");
        std::fs::create_dir_all(&shared).expect("the shared mount");
        let named = root.join("user-1000").join("kalareach");
        // Judged while nothing is there: the distribution's own.
        assert_eq!(
            root_for(&root.join("user-1000"), &[&shared]),
            named,
            "judged while nothing is there"
        );
        // Then a link takes the directory's place, and the root is made through it.
        std::os::unix::fs::symlink(&shared, root.join("user-1000")).expect("a link");
        create_private_tree(&named, &named).expect("the root is made in the shared mount");
        assert!(shared.join("kalareach").is_dir());
        let refused = refuse_shared_root(&named, &[&shared]).expect_err("the root is shared");
        assert!(refused.to_string().contains("shared between"), "{refused}");
        // The control: a root that is the distribution's own is let be.
        let own = root.join("own").join("kalareach");
        create_private_tree(&own, &own).expect("an ordinary root");
        refuse_shared_root(&own, &[&shared]).expect("an ordinary root is not refused");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A path whose part that does not exist holds a parent component lies nowhere that can be said
    /// before it is made, so it is not used: the runtime files go below the home directory. That is
    /// a Unix path's rule, where the filesystem resolves each `..` against the directory it has
    /// reached; Windows resolves it in the spelling before the filesystem sees the path, so there
    /// the path lies where its spelling says.
    #[cfg(unix)]
    #[test]
    fn a_missing_directory_that_climbs_out_again_is_not_taken_for_the_distributions_own() {
        let root = temporary_root("climbing-runtime");
        let shared = root.join("wslg");
        std::fs::create_dir_all(&shared).expect("the shared mount");
        let climbing = root.join("missing").join("..").join("wslg").join("run");
        assert_eq!(root_for(&climbing, &[&shared]), PathBuf::from(BELOW_HOME));
        // The control: the same path through directories that exist is the shared mount's, found by
        // where it lies, and an ordinary one beside it is not.
        std::fs::create_dir_all(shared.join("run")).expect("a directory");
        std::fs::create_dir_all(root.join("beside").join("..")).expect("a directory");
        assert_eq!(
            root_for(
                &root.join("beside").join("..").join("wslg").join("run"),
                &[&shared]
            ),
            PathBuf::from(BELOW_HOME)
        );
        assert_eq!(
            root_for(
                &root.join("beside").join("..").join("elsewhere"),
                &[&shared]
            ),
            PathBuf::from(BELOW_HOME),
            "a missing directory with a parent component is not taken for an ordinary one"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The shared mount is named whether or not this machine has it, so a runtime directory inside
    /// a mount that is not there is still not used.
    #[test]
    fn a_runtime_directory_below_a_shared_mount_this_machine_lacks_is_not_the_runtime_root() {
        let root = temporary_root("absent-shared");
        let shared = root.join("wslg");
        assert_eq!(
            root_for(&shared.join("runtime-dir"), &[&shared]),
            PathBuf::from(BELOW_HOME)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A directory that is on the storage a shared mount is a mount of its own of is shared, however
    /// it is reached: a bind mount of the shared directory elsewhere has the shared mount's device.
    /// A directory that is no mount shares its device with its neighbours, and that is no evidence.
    #[cfg(unix)]
    #[test]
    fn a_directory_on_the_shared_mounts_own_storage_is_shared_and_one_beside_a_plain_directory_is_not()
     {
        // Device numbers: the mount's own, the directory it is mounted in, and what a path has.
        assert!(is_that_mount(7, 7, 3), "on the mount's own storage");
        assert!(!is_that_mount(3, 7, 3), "on the storage the mount is in");
        assert!(
            !is_that_mount(3, 3, 3),
            "a directory that is no mount of its own shares the device of the one it is in"
        );
        // And as the machine reads it: no directory of this test is a mount of its own.
        let root = temporary_root("not-a-mount");
        let plain = root.join("plain");
        std::fs::create_dir_all(plain.join("run")).expect("a directory");
        assert!(!on_that_mount(&plain.join("run"), &plain));
        assert_eq!(
            root_for(&root.join("run"), &[&plain]),
            root.join("run").join("kalareach")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The controls: a runtime directory of the distribution's own is the root as it always was,
    /// and with none named the root is below the home directory.
    #[test]
    fn a_runtime_directory_of_the_distributions_own_is_the_runtime_root() {
        let root = temporary_root("own-runtime");
        let shared = root.join("wslg");
        std::fs::create_dir_all(&shared).expect("the shared mount");
        let alike = root.join("wslg-other").join("run");
        std::fs::create_dir_all(&alike).expect("a directory named like it");
        for own in [
            PathBuf::from(if cfg!(windows) {
                r"C:\run\user\1000"
            } else {
                "/run/user/1000"
            }),
            alike.clone(),
            root.join("elsewhere"),
        ] {
            assert_eq!(
                runtime_root_in(Some(own.clone().into()), &[&shared], no_home).expect("a root"),
                own.join("kalareach")
            );
        }
        assert_eq!(
            runtime_root_in(None, &[&shared], home).expect("a root"),
            PathBuf::from(BELOW_HOME)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The values of a variable that names a directory and holds none: it is not set, it is empty,
    /// or it is a path that begins in the directory a command runs in.
    fn values_that_name_no_directory() -> [Option<std::ffi::OsString>; 5] {
        [
            None,
            Some("".into()),
            Some("kalareach-test".into()),
            Some("./x".into()),
            Some("..".into()),
        ]
    }

    /// An absolute path on every system, which no case makes.
    fn given_directory() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            r"C:\kr-given"
        } else {
            "/kr-given"
        })
    }

    /// A variable's value is a path only when it is an absolute one.
    #[test]
    fn a_variable_names_a_directory_only_by_an_absolute_path() {
        for value in values_that_name_no_directory() {
            assert_eq!(absolute_path(value.clone()), None, "{value:?}");
        }
        let given = given_directory();
        assert_eq!(
            absolute_path(Some(given.clone().into_os_string())),
            Some(given)
        );
    }

    /// An empty or a relative runtime directory is the one that is not named, and the root is then
    /// below the home directory; an absolute one is the root's parent.
    #[test]
    fn a_runtime_directory_that_is_empty_or_relative_is_not_named() {
        let root = temporary_root("named-runtime");
        for value in values_that_name_no_directory() {
            assert_eq!(
                runtime_root_in(value.clone(), &[], home).expect("a root"),
                PathBuf::from(BELOW_HOME),
                "{value:?}"
            );
        }
        let given = root.join("given");
        assert_eq!(
            runtime_root_in(Some(given.clone().into_os_string()), &[], no_home).expect("a root"),
            given.join("kalareach")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// An empty or a relative state directory is the one that is not named, and the state root is
    /// then below the home directory; an absolute one is the root's parent.
    #[test]
    fn a_state_directory_that_is_empty_or_relative_is_not_named() {
        let below_home = PathBuf::from("/home/kala")
            .join(".local")
            .join("state")
            .join("kalareach");
        for value in values_that_name_no_directory() {
            assert_eq!(
                state_root_in(value.clone(), home).expect("a root"),
                below_home,
                "{value:?}"
            );
        }
        let given = given_directory();
        assert_eq!(
            state_root_in(Some(given.clone().into_os_string()), no_home).expect("a root"),
            given.join("kalareach")
        );
    }

    /// A home directory that is empty or relative is not one: it is refused as one that is not
    /// set, and an absolute one is taken as it is.
    #[test]
    fn a_home_directory_that_is_empty_or_relative_is_not_set() {
        for value in values_that_name_no_directory() {
            assert!(
                matches!(
                    home_in(value.clone()),
                    Err(IpcError::IdentityUnavailable {
                        what: "home directory",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
        let given = given_directory();
        assert_eq!(
            home_in(Some(given.clone().into_os_string())).expect("a home"),
            given
        );
    }

    /// An empty or a relative temporary directory is the one that is not set, and the runtime root
    /// is then the user's own directory below `/tmp`; an absolute one is the root's parent.
    #[test]
    fn a_temporary_directory_that_is_empty_or_relative_is_not_set() {
        for value in values_that_name_no_directory() {
            assert_eq!(
                runtime_root_in_temporary(value.clone(), 501),
                PathBuf::from("/tmp/kalareach-501"),
                "{value:?}"
            );
        }
        let given = given_directory();
        assert_eq!(
            runtime_root_in_temporary(Some(given.clone().into_os_string()), 501),
            given.join("kalareach")
        );
    }

    /// On Windows an empty or a relative local application data folder is the one that is not set,
    /// and neither root has a default then; an absolute one is the roots' parent.
    #[cfg(windows)]
    #[test]
    fn a_local_application_data_folder_that_is_empty_or_relative_is_not_set() {
        for value in values_that_name_no_directory() {
            assert!(
                matches!(
                    runtime_root_in_profile(value.clone()),
                    Err(IpcError::IdentityUnavailable {
                        what: "runtime directory",
                        ..
                    })
                ),
                "{value:?}"
            );
            assert!(
                matches!(
                    state_root_in_profile(value.clone()),
                    Err(IpcError::IdentityUnavailable {
                        what: "state directory",
                        ..
                    })
                ),
                "{value:?}"
            );
        }
        let given = given_directory();
        assert_eq!(
            runtime_root_in_profile(Some(given.clone().into_os_string())).expect("a root"),
            given.join("KalaReach").join("run")
        );
        assert_eq!(
            state_root_in_profile(Some(given.clone().into_os_string())).expect("a root"),
            given.join("KalaReach")
        );
    }

    #[test]
    fn directories_are_created_owner_only() {
        let root = temporary_root("dirs");
        let nested = root.join("a").join("b");
        create_private_tree(&root, &nested).expect("creates");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let mode = std::fs::metadata(&nested).expect("metadata").mode() & 0o777;
            assert_eq!(mode, OWNER_ONLY_DIRECTORY_MODE);
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_widened_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = temporary_root("widened");
        let target = root.join("run");
        create_private_tree(&root, &target).expect("creates");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let error = create_private_tree(&root, &target).expect_err("refuses");
        assert!(matches!(error, IpcError::DirectoryNotOwnerOnly { .. }));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Gives `directory` an access list of exactly `entries`.
    #[cfg(target_os = "macos")]
    fn give_list(directory: &Path, entries: &[exacl::AclEntry]) {
        exacl::setfacl(&[directory], entries, None).expect("an access list");
    }

    /// Sets the permission bits of `directory`.
    #[cfg(target_os = "macos")]
    fn give_mode(directory: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    /// KR-REQ-24.26: a list that gives nobody else anything does not refuse a directory: the
    /// denial the system puts on a home folder, and an entry for this user, leave an owner-only
    /// directory owner-only, and a directory that is open as well keeps its command.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_access_list_that_gives_nobody_else_anything_refuses_nothing() {
        let root = temporary_root("access-list-kept");
        let own = passwd_entry().expect("this user's account").name;
        let lists = [
            vec![exacl::AclEntry::deny_group(
                "everyone",
                exacl::Perm::DELETE,
                None,
            )],
            vec![exacl::AclEntry::allow_user(&own, exacl::Perm::READ, None)],
        ];
        for (index, entries) in lists.iter().enumerate() {
            let directory = root.join(format!("kept-{index}"));
            create_private_tree(&root, &directory).expect("creates");
            give_list(&directory, entries);
            create_private_tree(&root, &directory).expect("still owner-only");

            give_mode(&directory, 0o755);
            let error = create_private_tree(&root, &directory).expect_err("refuses a mode");
            assert!(
                matches!(error, IpcError::DirectoryNotOwnerOnly { .. }),
                "{error}"
            );
            assert!(error.mending_command().is_some(), "{error}");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-24.26: a list that cannot be read is not taken to be closed, so the directory is
    /// refused and no command is named for it; a file system that does not support lists has none
    /// to read. The error is made the way the library makes the errors of a read: it keeps the kind
    /// of the system's error and the path, and not the code.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_list_that_cannot_be_read_is_not_called_closed() {
        let own = || vec!["someone".to_owned()];
        let read_error = |code: i32| {
            std::io::Error::new(
                std::io::Error::from_raw_os_error(code).kind(),
                "File \"/x\": the system's words",
            )
        };
        let said = access_list_verdict(Err(read_error(libc::EACCES)), own)
            .expect("refuses what it cannot read");
        assert!(said.contains("could not be read"), "{said}");

        assert_eq!(
            access_list_verdict(Err(read_error(libc::EOPNOTSUPP)), own),
            None
        );
    }

    /// KR-REQ-24.26: an entry the library names by a number is not this user's, whether or not the
    /// system has a record of this user, since an account can be called by a number and a user
    /// number with no record is named by itself; this user's own entry, by the name the system's
    /// record gives, is. The numbers come from the account that runs the case, so the case does not
    /// depend on which account that is.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_entry_called_by_a_number_is_not_this_users() {
        let own_number = current_uid().to_string();
        let by_own_number = exacl::AclEntry::allow_user(&own_number, exacl::Perm::READ, None);
        let by_name = exacl::AclEntry::allow_user("someone", exacl::Perm::READ, None);
        let known = || {
            names_of_this_user(Some(PasswdEntry {
                name: "someone".to_owned(),
                home: None,
                shell: None,
            }))
        };
        assert!(access_list_verdict(Ok(vec![by_own_number.clone()]), known).is_some());
        assert_eq!(access_list_verdict(Ok(vec![by_name.clone()]), known), None);

        // A user whose account is called by a number: a list names another user number that has no
        // record by that number too, so the entry is not known to be this user's.
        let other_number = (u64::from(current_uid()) + 424_242).to_string();
        let numbered = || {
            names_of_this_user(Some(PasswdEntry {
                name: other_number.clone(),
                home: None,
                shell: None,
            }))
        };
        let by_other_number = exacl::AclEntry::allow_user(&other_number, exacl::Perm::READ, None);
        assert!(access_list_verdict(Ok(vec![by_other_number]), numbered).is_some());

        // An account called by the text of a GUID is named alike by an entry for a GUID that no
        // account has: the library gives that entry a user's kind and the GUID as its name.
        let guid = "7f3c2a10-0b1d-4a52-9d51-6a3f8f0e1c11";
        let guid_named = || {
            names_of_this_user(Some(PasswdEntry {
                name: guid.to_owned(),
                home: None,
                shell: None,
            }))
        };
        let by_guid = exacl::AclEntry::allow_user(guid, exacl::Perm::READ, None);
        assert!(access_list_verdict(Ok(vec![by_guid]), guid_named).is_some());

        let unknown = || names_of_this_user(None);
        assert!(access_list_verdict(Ok(vec![by_own_number]), unknown).is_some());
        assert!(access_list_verdict(Ok(vec![by_name]), unknown).is_some());
    }

    /// KR-REQ-24.26: an entry that gives another account any one of reading, writing and searching
    /// refuses an owner-only directory, whether it names a user or a group, with no command: the
    /// owner check does not look at one kind of grant only.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_entry_that_gives_another_account_any_access_refuses_the_directory() {
        use exacl::{AclEntry, Perm};

        let root = temporary_root("access-list-grants");
        // Another account than the one that runs the case: root is one unless root runs it.
        let other = if current_uid() == 0 { "nobody" } else { "root" };
        let grants = [
            AclEntry::allow_user(other, Perm::WRITE, None),
            AclEntry::allow_user(other, Perm::READ, None),
            AclEntry::allow_user(other, Perm::EXECUTE, None),
            AclEntry::allow_group("everyone", Perm::READ, None),
            AclEntry::allow_group("everyone", Perm::EXECUTE, None),
            AclEntry::allow_group("everyone", Perm::WRITE, None),
        ];
        for (index, grant) in grants.iter().enumerate() {
            let directory = root.join(format!("granted-{index}"));
            create_private_tree(&root, &directory).expect("creates");
            give_list(&directory, std::slice::from_ref(grant));
            let error = create_private_tree(&root, &directory)
                .expect_err(&format!("{grant:?} refuses the directory"));
            assert!(
                matches!(error, IpcError::DirectoryAccessRefused { .. }),
                "{grant:?}: {error}"
            );
            assert_eq!(error.mending_command(), None, "{grant:?}: {error}");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-24.26: an allow entry for an account not known to be this user's refuses a list
    /// wherever it stands and whatever it grants. Each row is a way the rule could be weakened
    /// into passing a list that lets another account in: skipping an entry that was inherited, one
    /// that only what is made inside inherits, or one of no permissions; reading the allows only up
    /// to the first deny; letting a later deny of the same name cancel an allow; and taking a
    /// group that goes by this user's short name for this user.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_allow_entry_for_another_account_refuses_wherever_it_stands_and_whatever_it_grants() {
        use exacl::{AclEntry, Flag, Perm};

        let own = || vec!["someone".to_owned()];
        let inside_only = Flag::FILE_INHERIT | Flag::DIRECTORY_INHERIT | Flag::ONLY_INHERIT;
        let lists = [
            (
                "an inherited entry",
                vec![AclEntry::allow_user("other", Perm::READ, Flag::INHERITED)],
            ),
            (
                "an entry that only what is made inside inherits",
                vec![AclEntry::allow_user("other", Perm::READ, inside_only)],
            ),
            (
                "an entry of no permissions",
                vec![AclEntry::allow_user("other", Perm::empty(), None)],
            ),
            (
                "an allow that follows a deny",
                vec![
                    AclEntry::deny_user("someone", Perm::DELETE, None),
                    AclEntry::allow_user("other", Perm::READ, None),
                ],
            ),
            (
                "an allow that a later deny of the same name cancels",
                vec![
                    AclEntry::allow_user("other", Perm::READ, None),
                    AclEntry::deny_user("other", Perm::READ, None),
                ],
            ),
            (
                "a group that goes by this user's short name",
                vec![AclEntry::allow_group("someone", Perm::READ, None)],
            ),
            (
                "an allow for another account after this user's own",
                vec![
                    AclEntry::allow_user("someone", Perm::READ, None),
                    AclEntry::allow_user("other", Perm::READ, None),
                ],
            ),
        ];
        for (what, entries) in lists {
            assert!(
                access_list_verdict(Ok(entries), own).is_some(),
                "{what} refuses the list"
            );
        }
    }

    /// KR-REQ-24.26: an account whose name has a digit in it, or is not all digits, is known by
    /// that name: only a name that is all digits, or the text of a GUID, is not.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_account_with_a_digit_in_its_name_is_still_known_by_its_name() {
        for name in ["user1", "r2d2", "7zip"] {
            let known = || {
                names_of_this_user(Some(PasswdEntry {
                    name: name.to_owned(),
                    home: None,
                    shell: None,
                }))
            };
            assert_eq!(known(), vec![name.to_owned()], "{name}");
            let own = exacl::AclEntry::allow_user(name, exacl::Perm::READ, None);
            assert_eq!(access_list_verdict(Ok(vec![own]), known), None, "{name}");
        }
    }

    /// KR-REQ-24.26: the same weakenings, through the lists a directory carries. A list that the
    /// system keeps as it was set refuses the directory, whatever its entries say.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_directory_whose_list_lets_another_account_in_by_any_entry_is_refused() {
        use exacl::{AclEntry, Flag, Perm};

        let root = temporary_root("access-list-entries");
        let other = if current_uid() == 0 { "nobody" } else { "root" };
        let inside_only = Flag::FILE_INHERIT | Flag::DIRECTORY_INHERIT | Flag::ONLY_INHERIT;
        let lists = [
            (
                "an entry that only what is made inside inherits",
                vec![AclEntry::allow_user(other, Perm::READ, inside_only)],
            ),
            (
                "an entry of no permissions",
                vec![AclEntry::allow_user(other, Perm::empty(), None)],
            ),
            (
                "an allow that follows a deny",
                vec![
                    AclEntry::deny_group("everyone", Perm::DELETE, None),
                    AclEntry::allow_user(other, Perm::READ, None),
                ],
            ),
            (
                "an allow that a later deny of the same name cancels",
                vec![
                    AclEntry::allow_user(other, Perm::READ, None),
                    AclEntry::deny_user(other, Perm::READ, None),
                ],
            ),
        ];
        for (index, (what, entries)) in lists.iter().enumerate() {
            let directory = root.join(format!("entries-{index}"));
            create_private_tree(&root, &directory).expect("creates");
            give_list(&directory, entries);
            let error = create_private_tree(&root, &directory)
                .expect_err(&format!("{what} refuses the directory"));
            assert!(
                matches!(error, IpcError::DirectoryAccessRefused { .. }),
                "{what}: {error}"
            );
            assert_eq!(error.mending_command(), None, "{what}: {error}");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-24.26: a root made below a directory whose list is inheritable takes the entries of
    /// that list, which the directory above a root is not checked for, and the root is refused for
    /// them: an inherited entry is an entry.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_root_made_below_an_inheritable_entry_takes_it_and_is_refused() {
        use exacl::{AclEntry, Flag, Perm};

        let above = temporary_root("access-list-inherited");
        let other = if current_uid() == 0 { "nobody" } else { "root" };
        give_list(
            &above,
            &[AclEntry::allow_user(
                other,
                Perm::READ,
                Flag::FILE_INHERIT | Flag::DIRECTORY_INHERIT,
            )],
        );
        let root = above.join("kalareach");
        let error = create_private_tree(&root, &root.join("run"))
            .expect_err("a root that inherited an allow for another account is refused");
        assert!(
            matches!(error, IpcError::DirectoryAccessRefused { .. }),
            "{error}"
        );
        std::fs::remove_dir_all(&above).ok();
    }

    #[test]
    fn publication_is_atomic_and_owner_only() {
        let root = temporary_root("publish");
        create_private_tree(&root, &root.join("sessions")).expect("directory");
        let target = root.join("sessions").join("descriptor.kr");
        write_owner_only_file(&target, b"first").expect("writes");
        write_owner_only_file(&target, b"second").expect("replaces");
        assert_eq!(std::fs::read(&target).expect("reads"), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let mode = std::fs::metadata(&target).expect("metadata").mode() & 0o777;
            assert_eq!(mode, OWNER_ONLY_FILE_MODE);
        }
        // No temporary file is left behind.
        let leftovers = std::fs::read_dir(target.parent().expect("parent"))
            .expect("read dir")
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(leftovers, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_over_long_socket_path_names_its_limit() {
        let long = PathBuf::from("/".to_owned() + &"x".repeat(MAX_SOCKET_PATH_LEN + 8));
        let error = Endpoint::from_path(long).expect_err("refuses");
        assert!(matches!(error, IpcError::SocketPathTooLong { .. }));
    }

    /// KR-REQ-03.08: an environment identity binds one installation and one operating-system
    /// user. Each installation's state root holds its own random identity, written once and read
    /// back unchanged, so two installations on one machine are two environments rather than one
    /// machine's fingerprint; the identity lives in a file this user owns inside a directory this
    /// user owns, and nobody else is granted either (on Unix the modes are `0600` and `0700`, and
    /// on Windows each access-control list names this user and the machine's own accounts only);
    /// and an installation's default state root is inside this user's own profile.
    #[test]
    fn an_environment_identity_is_one_installations_and_one_users() {
        let root = temporary_root("bound");
        let first = HostPaths::new(root.join("r1"), root.join("s1")).expect("roots");
        let second = HostPaths::new(root.join("r2"), root.join("s2")).expect("roots");
        let one = first.open_environment_id().expect("allocates");
        let other = second.open_environment_id().expect("allocates");
        assert_ne!(one, other, "two installations are two environments");
        assert_eq!(
            HostPaths::new(root.join("r1"), root.join("s1"))
                .expect("roots")
                .open_environment_id()
                .expect("reads"),
            one,
            "an installation keeps its identity"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;

            let file = std::fs::metadata(first.environment_id_file()).expect("the identity file");
            assert_eq!(file.mode() & 0o777, OWNER_ONLY_FILE_MODE);
            assert_eq!(file.uid(), current_uid());
            let directory = std::fs::metadata(first.state_root()).expect("the state root");
            assert_eq!(directory.mode() & 0o777, OWNER_ONLY_DIRECTORY_MODE);
            assert_eq!(directory.uid(), current_uid());
        }
        #[cfg(unix)]
        if cfg!(target_os = "macos") || absolute_path(std::env::var_os("XDG_STATE_HOME")).is_none()
        {
            assert!(
                default_state_root()
                    .expect("a default state root")
                    .starts_with(home_directory().expect("a home directory")),
                "an installation's own state is kept in its user's home"
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            // The same question asked of the access-control lists, read back from handles: each
            // is owned by this user and grants nobody but this user and the machine's own
            // accounts, and the state root's list is protected from the directory above it.
            check_access_list(
                opened(first.state_root()).as_handle(),
                "the state root",
                true,
            )
            .expect("the state root is this user's alone");
            let file = std::fs::File::open(first.environment_id_file()).expect("the identity file");
            check_access_list(file.as_handle(), "the identity file", false)
                .expect("the identity file is this user's alone");
            let profile = std::env::var_os("LOCALAPPDATA").expect("this user's local profile");
            assert!(
                default_state_root()
                    .expect("a default state root")
                    .starts_with(profile),
                "an installation's own state is kept in its user's profile"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_uncertain_allocation_cannot_witness_the_published_identity() {
        for visible in [false, true] {
            let root = temporary_root("uncertain");
            let paths = HostPaths::new(root.join("run"), root.join("state")).expect("roots");
            let state = paths.state_root().to_owned();
            let (send, receive) = std::sync::mpsc::channel();
            BEFORE_PUBLISHING.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |temporary| {
                    let text = std::fs::read_to_string(temporary).expect("private file");
                    let Some(id) = text
                        .strip_prefix("1 ")
                        .and_then(|s| s.strip_suffix(" allocated\n"))
                    else {
                        return;
                    };
                    let candidate = EnvironmentId::new(id.parse().expect("identifier"));
                    send.send(candidate).expect("allocation");
                    if visible {
                        std::fs::rename(temporary, allocation_path(&state, candidate))
                            .expect("uncertain publication");
                    } else {
                        std::fs::remove_file(temporary).expect("failed publication");
                    }
                }));
            });
            let published = paths.open_environment_id().expect("identity without setup");
            BEFORE_PUBLISHING.with(|hook| *hook.borrow_mut() = None);
            let attempted = receive.try_recv().expect("attempted allocation");
            assert_ne!(
                published, attempted,
                "never publish an uncertain allocation"
            );
            assert_eq!(
                allocation_path(paths.state_root(), attempted).exists(),
                visible
            );
            assert!(!allocation_path(paths.state_root(), published).exists());
            assert_eq!(
                paths.open_environment_id().expect("same identity"),
                published
            );
            std::fs::remove_dir_all(root).ok();
        }
    }

    #[test]
    fn only_the_published_identity_keeps_its_allocation() {
        let root = temporary_root("competing");
        let paths = HostPaths::new(root.join("run"), root.join("state")).expect("roots");
        let other = paths.clone();
        BEFORE_PUBLISHING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |temporary| {
                let text = std::fs::read_to_string(temporary).expect("private file");
                let Ok(id) = text.trim().parse::<Uuid>() else {
                    return;
                };
                let proof = allocation_path(other.state_root(), EnvironmentId::new(id));
                assert_eq!(
                    read_owner_only_file(&proof, 128).expect("private witness"),
                    Some(format!("1 {id} allocated\n").into_bytes())
                );
                let winner = other.clone();
                std::thread::spawn(move || winner.open_environment_id().expect("winner"))
                    .join()
                    .expect("published");
            }));
        });
        let id = paths
            .open_environment_id()
            .expect("the losing allocator reads the winner");
        BEFORE_PUBLISHING.with(|hook| *hook.borrow_mut() = None);
        let proof = allocation_path(paths.state_root(), id);
        assert_eq!(
            read_owner_only_file(&proof, 128).expect("private winner"),
            Some(format!("1 {id} allocated\n").into_bytes())
        );
        assert_eq!(
            std::fs::read_dir(paths.state_root())
                .expect("state")
                .filter(|entry| entry
                    .as_ref()
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with("environment-new-"))
                .take(2)
                .count(),
            1
        );
        std::fs::remove_file(proof).expect("lost witness");
        assert_eq!(paths.open_environment_id().expect("read"), id);
        assert!(!allocation_path(paths.state_root(), id).exists());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn an_environment_identity_is_allocated_once_and_then_read() {
        let root = temporary_root("identity");
        let paths = HostPaths::new(root.join("run"), root.join("state")).expect("roots");
        let first = paths.open_environment_id().expect("allocates");
        let second = paths.open_environment_id().expect("reads");
        assert_eq!(first, second);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A host that was given relative roots holds absolute ones.
    ///
    /// The roots travel: a worker is started in a directory of its own and is told where the
    /// installation is, and a relative root would send it somewhere else. Everything derived from
    /// them travels with them, including the endpoint one process signs and another compares.
    #[test]
    fn a_relative_root_is_resolved_where_the_host_is_built() {
        let paths = HostPaths::new("kr-relative-runtime", "kr-relative-state").expect("roots");
        let here = std::env::current_dir().expect("this process has a directory");
        assert_eq!(paths.runtime_root(), here.join("kr-relative-runtime"));
        assert_eq!(paths.state_root(), here.join("kr-relative-state"));
        let environment = paths.environment(EnvironmentId::new(crate::new_uuid()));
        assert!(environment.runtime_dir().is_absolute());
        assert!(environment.state_dir().is_absolute());
        assert!(
            environment
                .worker_dir(SessionId::new(crate::new_uuid()))
                .starts_with(paths.state_root()),
            "and every path below them stays inside the root it was derived from"
        );
    }

    #[test]
    fn an_ordinary_parent_directory_is_accepted() {
        // The platform temporary directory is world-writable by design and the user cache
        // directory is usually group-readable. Neither is KalaReach's to change.
        let root = std::env::temp_dir().join(format!("kr-parent-{}", crate::new_uuid()));
        let nested = root.join("run").join("ab12cd34");
        create_private_tree(&root, &nested).expect("creates under an ordinary parent");
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-24.26: a directory above a root that is missing is made owner-only, and one that is
    /// there is left as it is, since it is not KalaReach's; a file in the way is an error.
    #[cfg(unix)]
    #[test]
    fn a_missing_parent_of_a_root_is_made_owner_only_and_an_existing_one_is_left_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        // Under the mask a login starts with, so that a parent made without a mode of its own comes
        // out 0755 here whoever runs the suite.
        let _login = crate::testing::LoginUmask::hold();
        let base = std::env::temp_dir().join(format!("kr-parent-mode-{}", crate::new_uuid()));
        std::fs::create_dir(&base).expect("a directory above");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).expect("opened");
        let root = base.join("one").join("two").join("root");
        create_private_tree(&root, &root).expect("makes the root and what is above it");
        for made in [base.join("one"), base.join("one").join("two"), root.clone()] {
            let mode = std::fs::metadata(&made).expect("made").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", made.display());
        }
        let mode = std::fs::metadata(&base).expect("kept").permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "a directory that was there is not changed");

        std::fs::write(base.join("file"), b"").expect("a file");
        let blocked = base.join("file").join("two").join("root");
        assert!(create_private_tree(&blocked, &blocked).is_err());
        std::fs::remove_dir_all(&base).ok();
    }

    /// Makes `link` a symbolic link to `target`, or says why this machine would not.
    ///
    /// Windows asks for a privilege to create one, held by an elevated account or by a machine in
    /// developer mode and by nothing else. A machine that withholds it is reported rather than
    /// treated as a pass: the check under test is the same on both platforms, and only the making
    /// of the link differs.
    fn link_to(target: &Path, link: &Path) -> std::result::Result<(), String> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).map_err(|error| error.to_string())
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).map_err(|error| error.to_string())
        }
    }

    #[test]
    fn a_symbolic_link_is_never_used_as_a_private_directory() {
        let root = temporary_root("symlink");
        let elsewhere = root.join("elsewhere");
        create_private_tree(&root, &elsewhere).expect("creates");
        let link = root.join("link");
        match link_to(&elsewhere, &link) {
            Ok(()) => {
                let error = create_private_tree(&root, &link).expect_err("refuses");
                assert!(matches!(error, IpcError::Io { .. }));
            }
            Err(refusal) => {
                // Nothing here is asserted about a link this machine would not make, and a runner
                // hides a printed line unless the test fails. So the refusal is named where a
                // reader will see it: the test's own name says it did not establish what it is
                // for, and the reason says why.
                panic!(
                    "this machine would not create a symbolic link, so the refusal of one was not \
                     exercised. On Windows that needs an elevated account or developer mode; see \
                     docs/host/README.md. The operating system said: {refusal}"
                );
            }
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-24.26: a root given with a final separator through a symbolic link is checked as the
    /// link, not as the directory it points to: it is refused as a link and names no command, though
    /// the directory behind it is one that `chmod 700` would mend, and that directory is left alone.
    #[cfg(unix)]
    #[test]
    fn a_root_given_with_a_final_separator_is_checked_as_the_link_it_names() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = temporary_root("final-separator");
        let behind = base.join("behind");
        std::fs::create_dir(&behind).expect("the directory behind the link");
        std::fs::set_permissions(&behind, std::fs::Permissions::from_mode(0o755)).expect("opened");
        let link = base.join("link");
        std::os::unix::fs::symlink(&behind, &link).expect("a link");

        let named = PathBuf::from(format!("{}/", link.display()));
        let error = create_private_tree(&named, &named).expect_err("a link is refused");
        assert!(
            matches!(
                error,
                IpcError::Io {
                    operation: "open",
                    ..
                }
            ),
            "refused as a link: {error}"
        );
        assert_eq!(error.mending_command(), None, "{error}");
        assert!(!error.to_string().contains("chmod"), "{error}");

        // A directory that is not a link, given the same way, is refused under the name it was
        // given, which is the one a caller that shows the configured root finds.
        let real = PathBuf::from(format!("{}/", behind.display()));
        match create_private_tree(&real, &real).expect_err("a directory open to others") {
            IpcError::DirectoryNotOwnerOnly { path, .. } => {
                assert_eq!(
                    path.as_os_str(),
                    real.as_os_str(),
                    "the path as it was given"
                );
            }
            other => panic!("refused as a mode: {other}"),
        }
        let mode = std::fs::metadata(&behind)
            .expect("kept")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "the directory behind the link is not touched");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn one_caller_wins_the_environment_identity() {
        let root = temporary_root("race");
        let paths = HostPaths::new(root.join("r"), root.join("s")).expect("roots");
        let first = paths.open_environment_id().expect("allocates");
        // A second caller that would have generated its own identity must read the winner's.
        let second = paths.open_environment_id().expect("reads");
        assert_eq!(first, second);
        // The file is created exclusively, so a second create attempt is refused rather than
        // replacing the winner.
        let error = create_new_owner_only_file(&paths.environment_id_file(), b"other")
            .expect_err("refuses");
        assert!(matches!(
            error,
            IpcError::Io { ref source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_state_directory_alone_is_made_with_its_marker_and_no_runtime_directory() {
        let root = temporary_root("state-only");
        let paths = HostPaths::new(root.join("r"), root.join("s")).expect("roots");
        let environment = paths.environment(EnvironmentId::new(Uuid::from_bytes([9_u8; 16])));
        environment.create_state_dir().expect("the state directory");
        let marker = environment.state_dir().join(ENVIRONMENT_MARKER);
        assert_eq!(
            std::fs::read_to_string(&marker).expect("the marker").trim(),
            environment.environment_id().to_string()
        );
        let inside = std::fs::read_dir(environment.state_dir())
            .expect("the directory")
            .count();
        assert_eq!(inside, 1, "only the marker is in it");
        assert!(
            !environment.runtime_dir().exists(),
            "no runtime directory was made"
        );
        // The whole tree made afterwards is the one `create` has always made.
        environment.create().expect("the rest");
        assert!(environment.journals_dir().is_dir());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_prefix_collision_is_refused_rather_than_shared() {
        let root = temporary_root("collision");
        let paths = HostPaths::new(root.join("r"), root.join("s")).expect("roots");
        let mut first_bytes = [7_u8; 16];
        first_bytes[15] = 1;
        let mut second_bytes = first_bytes;
        second_bytes[15] = 2;
        let first = paths.environment(EnvironmentId::new(Uuid::from_bytes(first_bytes)));
        let second = paths.environment(EnvironmentId::new(Uuid::from_bytes(second_bytes)));
        assert_eq!(first.runtime_dir(), second.runtime_dir());
        first.create().expect("claims");
        let error = second.create().expect_err("refuses");
        assert!(matches!(error, IpcError::EnvironmentPrefixCollision { .. }));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn endpoint_names_stay_inside_the_platform_limit() {
        let root = temporary_root("endpoints");
        let paths = HostPaths::new(root.join("run"), root.join("state")).expect("roots");
        let environment = paths.environment(EnvironmentId::new(Uuid::NIL));
        environment.create().expect("directories");
        environment.controller_endpoint().expect("fits");
        environment.rendezvous_endpoint().expect("fits");
        environment.attachment_chunk_endpoint().expect("fits");
        environment
            .worker_endpoint(DisplayNumber::new(999_999))
            .expect("fits");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_attachment_chunk_endpoint_is_its_own_beside_the_control_endpoint() {
        let root = temporary_root("chunks");
        let paths = HostPaths::new(root.join("run"), root.join("state")).expect("roots");
        let environment = paths.environment(EnvironmentId::new(Uuid::from_bytes([2; 16])));
        let chunks = environment.attachment_chunk_endpoint().expect("fits");
        let control = environment.controller_endpoint().expect("fits");
        assert_ne!(chunks, control);
        assert_ne!(chunks, environment.rendezvous_endpoint().expect("fits"));
        #[cfg(unix)]
        {
            assert_eq!(chunks.as_path().parent(), control.as_path().parent());
            assert!(chunks.as_text().ends_with("/t.sock"));
        }
        #[cfg(windows)]
        assert!(chunks.as_text().ends_with("-t"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Opens a directory the way the owner-only check does.
    #[cfg(windows)]
    fn opened(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;

        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .expect("opens the directory")
    }

    #[cfg(windows)]
    #[test]
    fn a_private_directory_carries_a_protected_owner_only_list() {
        use std::os::windows::io::AsHandle as _;

        let root = temporary_root("acl-owner");
        let path = root.join("private");
        create_private_directory(&path).expect("creates");

        check_access_list(opened(&path).as_handle(), "the directory", true)
            .expect("the list is this host's own and nothing above it can widen it");

        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_that_grants_another_account_is_refused() {
        let root = temporary_root("acl-wide");
        let path = root.join("wide");
        // `WD` is the Everyone group and `GA` is full control.
        windows::create_directory_with_list(&path, "D:P(A;;GA;;;OW)(A;;GA;;;WD)").expect("creates");

        let error = create_private_directory(&path).expect_err("refuses");

        assert!(
            matches!(
                &error,
                IpcError::DirectoryAccessRefused { detail, .. } if detail.contains("grants access to")
            ),
            "a list naming Everyone is refused, got {error}"
        );
        assert_eq!(
            error.code(),
            kr_protocol::error::ErrorCode::PermissionDenied
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// An entry that names an identifier no account on this machine holds is refused as any other
    /// account is. Such an entry is what a machine made from a copied image carries for accounts of
    /// the machine it was copied from, and it is no more the owner's, nor an account that already
    /// holds this machine, than a named account is: nothing here can tell it from an account that
    /// exists elsewhere, and a machine that joins a domain can give it one. The owner's own list is
    /// the control.
    #[cfg(windows)]
    #[test]
    fn an_entry_naming_an_identifier_no_account_holds_is_refused_as_another_account_is() {
        let root = temporary_root("acl-unknown");
        let path = root.join("unknown");
        windows::create_directory_with_list(&path, "D:P(A;;GA;;;OW)(A;;GRGX;;;S-1-5-21-1-2-3-4)")
            .expect("creates");

        let error = create_private_directory(&path).expect_err("refuses");

        assert!(
            matches!(
                &error,
                IpcError::DirectoryAccessRefused { detail, .. } if detail.contains("S-1-5-21-1-2-3-4")
            ),
            "an entry for an identifier no account holds is refused by name, got {error}"
        );
        let control = root.join("control");
        windows::create_directory_with_list(&control, "D:P(A;;GA;;;OW)").expect("creates");
        create_private_directory(&control).expect("the owner's own list is adopted");

        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_that_inherits_its_list_is_adopted_but_is_not_a_boundary() {
        use std::os::windows::io::AsHandle as _;

        let root = temporary_root("acl-inherited");
        let path = root.join("inherited");
        // Created without a list of its own, so it inherits the one above it.
        std::fs::create_dir(&path).expect("creates");

        let refusal = check_access_list(opened(&path).as_handle(), "the directory", true)
            .expect_err("a directory that inherits its list is not a boundary");
        assert!(
            matches!(refusal, AccessListRefusal::Policy(detail) if detail.contains("inherits")),
            "the refusal names inheritance"
        );
        // The entries it inherited name this user, the local system and the administrators group,
        // so it is still a directory this host can use.
        create_private_directory(&path).expect("adopts a directory of this user's own");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Runs one command-line tool and fails the test when it fails.
    #[cfg(windows)]
    fn run(program: &str, arguments: &[&std::ffi::OsStr]) -> String {
        let output = std::process::Command::new(program)
            .args(arguments)
            .output()
            .unwrap_or_else(|error| panic!("{program} starts: {error}"));
        let printed = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "{program} failed: {printed}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        printed
    }

    /// KR-REQ-03.08: the owner-only reader, which reads the environment identity, checks the file's
    /// access-control list, so a file whose list has been widened is refused rather than read. As
    /// written the file is owner-only and reads; granting Everyone makes the next read refuse it.
    #[cfg(windows)]
    #[test]
    fn a_widened_owner_only_file_is_refused_by_the_reader() {
        let root = temporary_root("owner-only-read");
        let path = root.join("run").join("environment");
        create_private_tree(&root, path.parent().expect("a directory")).expect("the tree");
        write_owner_only_file(&path, b"an environment identity").expect("writes");
        assert_eq!(
            read_owner_only_file(&path, 128)
                .expect("reads")
                .expect("present"),
            b"an environment identity",
            "as written it is owner-only and reads"
        );
        run(
            "icacls.exe",
            &[path.as_os_str(), "/grant".as_ref(), "*S-1-1-0:F".as_ref()],
        );
        let error = read_owner_only_file(&path, 128).expect_err("a widened file is refused");
        assert_eq!(
            error.code(),
            kr_protocol::error::ErrorCode::PermissionDenied
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A directory under the system's temporary directory that inherits its list from the one
    /// above, as a person's own directories do, removed when the test ends however it ends.
    #[cfg(windows)]
    struct Inheriting(PathBuf);

    #[cfg(windows)]
    impl Inheriting {
        fn new(name: &str) -> Self {
            let suffix = crate::new_uuid().to_string();
            let path = std::env::temp_dir().join(format!("kr-access-{name}-{}", &suffix[..8]));
            std::fs::create_dir(&path).expect("a directory that inherits its list");
            Self(path)
        }

        /// A file of this directory's own, made as any program makes one.
        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, name).expect("a file made in the directory");
            path
        }

        /// A file made with one explicit descriptor.
        fn described(&self, name: &str, descriptor: &str) -> PathBuf {
            described_file(&self.0, name, descriptor)
        }
    }

    /// A file of `directory` made with one explicit descriptor.
    #[cfg(windows)]
    fn described_file(directory: &Path, name: &str, descriptor: &str) -> PathBuf {
        let path = directory.join(name);
        create_file_with_descriptor(&path, descriptor)
            .unwrap_or_else(|error| panic!("{name} is created with {descriptor}: {error}"));
        path
    }

    #[cfg(windows)]
    impl Drop for Inheriting {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Reads who can reach a file, failing the test when it cannot.
    #[cfg(windows)]
    fn access(path: &Path) -> FileAccess {
        FileAccess::of(path)
            .unwrap_or_else(|refusal| panic!("{} is read: {refusal:?}", path.display()))
    }

    /// The text of this account's identifier, as the system's own tool writes it, and so not read
    /// from the code under test.
    #[cfg(windows)]
    fn this_account() -> String {
        let printed = run(
            "whoami.exe",
            &[
                "/user".as_ref(),
                "/fo".as_ref(),
                "csv".as_ref(),
                "/nh".as_ref(),
            ],
        );
        printed
            .trim()
            .rsplit(',')
            .next()
            .expect("a last column")
            .trim_matches('"')
            .to_owned()
    }

    /// The descriptor an owner-only file is meant to be made with, spelled out here for `user`: it
    /// is owned by the account, and its protected list names the account, the local system and the
    /// administrators group.
    #[cfg(windows)]
    fn the_owner_only_descriptor(user: &str) -> String {
        format!("O:{user}D:P(A;;GA;;;{user})(A;;GA;;;SY)(A;;GA;;;BA)")
    }

    /// Gives the users' group a right that every file made in `directory` inherits, as a profile's
    /// folder does for the accounts that a managed or imaged machine names there.
    #[cfg(windows)]
    fn pass_the_users_group_down(directory: &Inheriting) {
        run(
            "icacls.exe",
            &[
                directory.0.as_os_str(),
                "/grant".as_ref(),
                "*S-1-5-32-545:(OI)(CI)M".as_ref(),
            ],
        );
    }

    /// A file written in a folder that passes another account's entry down carries none of it, so
    /// the reader that refuses such an entry accepts what both writers made.
    #[cfg(windows)]
    #[test]
    fn a_file_written_where_the_folder_passes_a_group_down_is_still_read() {
        let directory = Inheriting::new("passes-down");
        pass_the_users_group_down(&directory);
        let replaced = directory.0.join("replaced");
        let written = write_owner_only_file(&replaced, b"kept");
        assert!(
            written.is_ok(),
            "the replacing writer writes here: {written:?}"
        );
        let created = directory.0.join("created");
        let made = create_new_owner_only_file(&created, b"kept");
        assert!(made.is_ok(), "the creating writer writes here: {made:?}");
        for path in [&replaced, &created] {
            let read = read_owner_only_file(path, 64);
            assert_eq!(
                read.as_ref().ok(),
                Some(&Some(b"kept".to_vec())),
                "the reader accepts {}: {read:?}",
                path.display()
            );
        }
    }

    /// A file either writer makes carries the one list they are meant to give, whatever its folder
    /// passes down: owned by the account that wrote it, protected, and naming that account, the
    /// local system and the administrators group. A replacement carries it too.
    #[cfg(windows)]
    #[test]
    fn a_written_file_carries_the_owner_only_list_and_nothing_its_folder_passes_down() {
        let directory = Inheriting::new("exact-list");
        pass_the_users_group_down(&directory);
        let expected =
            access(&directory.described("expected", &the_owner_only_descriptor(&this_account())));
        let replaced = directory.0.join("replaced");
        let first = write_owner_only_file(&replaced, b"first");
        assert!(first.is_ok(), "the first write: {first:?}");
        assert_eq!(access(&replaced), expected, "after the first write");
        let second = write_owner_only_file(&replaced, b"second");
        assert!(second.is_ok(), "the replacement: {second:?}");
        assert_eq!(access(&replaced), expected, "after a replacement");
        let created = directory.0.join("created");
        let made = create_new_owner_only_file(&created, b"first");
        assert!(made.is_ok(), "the creation: {made:?}");
        assert_eq!(access(&created), expected, "after a creation");
    }

    /// A new file has its list from the first moment it exists: its folder passes the users' group
    /// down, and a program that looks at the file as soon as the call that made it returns finds
    /// the owner-only list already there.
    #[cfg(windows)]
    #[test]
    fn a_new_file_has_its_list_from_the_first_moment_it_exists() {
        let directory = Inheriting::new("first-moment");
        pass_the_users_group_down(&directory);
        let expected =
            access(&directory.described("expected", &the_owner_only_descriptor(&this_account())));
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let looked = std::rc::Rc::clone(&seen);
        AFTER_CREATING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |new: &Path| {
                looked
                    .borrow_mut()
                    .push(FileAccess::of(new).map_err(|refusal| format!("{refusal:?}")));
            }));
        });
        let written = write_owner_only_file(&directory.0.join("file"), b"content");
        AFTER_CREATING.with(|hook| *hook.borrow_mut() = None);
        assert!(written.is_ok(), "the write: {written:?}");
        let seen = seen.take();
        assert_eq!(
            seen.len(),
            1,
            "the file was looked at once, when it was made"
        );
        assert_eq!(
            seen[0].as_ref(),
            Ok(&expected),
            "what the first look at the new file found"
        );
    }

    /// A file made with a list this host does not accept is not written into or published by
    /// either writer, a file already at the destination is as it was, and the folder holds nothing
    /// else afterwards. The lists are three that a volume that keeps none, or a folder that
    /// overrides what a creation asks for, could give: one that is not protected, one that names
    /// everyone, and none at all.
    #[cfg(windows)]
    #[test]
    fn a_file_made_with_a_list_that_is_refused_is_never_written_or_published() {
        let directory = Inheriting::new("refused-list");
        pass_the_users_group_down(&directory);
        let target = directory.0.join("target");
        write_owner_only_file(&target, b"kept").expect("a first write");
        let user = this_account();
        let refused = [
            (
                "a list that is not protected",
                format!("O:{user}D:(A;;GA;;;{user})(A;;GA;;;SY)(A;;GA;;;BA)"),
            ),
            (
                "a list that names everyone",
                format!("O:{user}D:P(A;;GA;;;{user})(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;WD)"),
            ),
            ("no list at all", format!("O:{user}D:NO_ACCESS_CONTROL")),
        ];
        for (what, descriptor) in refused {
            DESCRIPTOR.with(|chosen| *chosen.borrow_mut() = Some(descriptor));
            let replaced = write_owner_only_file(&target, b"changed");
            let created = create_new_owner_only_file(&directory.0.join("fresh"), b"changed");
            DESCRIPTOR.with(|chosen| *chosen.borrow_mut() = None);
            assert!(replaced.is_err(), "{what}: the replacing writer fails");
            assert!(created.is_err(), "{what}: the creating writer fails");
            assert_eq!(
                std::fs::read(&target).expect("the destination reads"),
                b"kept",
                "{what}: the destination is as it was"
            );
            assert_eq!(
                names_in(&directory.0),
                vec!["target".to_owned()],
                "{what}: nothing is left beside it"
            );
        }
    }

    /// A new file whose list is not protected and records no entry as inherited is refused by the
    /// read back of both writers. The call that reads a list for the reader reports such a list
    /// protected, so the refusal rests on the file's own descriptor: a list made without
    /// protection in the creating call is what a folder or a volume that overrides the creation
    /// could leave.
    #[cfg(windows)]
    #[test]
    fn a_new_file_with_an_unprotected_list_that_records_no_inherited_entry_is_refused() {
        let directory = Inheriting::new("unprotected-bare");
        pass_the_users_group_down(&directory);
        let user = this_account();
        let descriptor = format!("O:{user}D:(A;;GA;;;{user})(A;;GA;;;SY)(A;;GA;;;BA)");
        let bare = directory.described("bare", &descriptor);
        assert!(
            access(&bare).records_nothing_set_here(),
            "the descriptor makes a file that records nothing set on it and is not protected"
        );
        let target = directory.0.join("target");
        write_owner_only_file(&target, b"kept").expect("a first write");
        DESCRIPTOR.with(|chosen| *chosen.borrow_mut() = Some(descriptor));
        let replaced = write_owner_only_file(&target, b"changed");
        let created = create_new_owner_only_file(&directory.0.join("fresh"), b"changed");
        DESCRIPTOR.with(|chosen| *chosen.borrow_mut() = None);
        for (what, written) in [("replacing", replaced), ("creating", created)] {
            assert!(
                written.is_err(),
                "the {what} writer fails on a list that is not protected"
            );
            assert!(
                format!("{written:?}").contains("inherits its access-control list"),
                "the {what} writer says the list is not protected: {written:?}"
            );
        }
        assert_eq!(
            std::fs::read(&target).expect("the destination reads"),
            b"kept",
            "the destination is as it was"
        );
        assert_eq!(
            names_in(&directory.0),
            vec!["bare".to_owned(), "target".to_owned()],
            "nothing is left beside the two files"
        );
    }

    /// A destination whose parent holds a NUL, in the two spellings a name can reach the system
    /// in: as it is, which the standard library's own conversion refuses, and verbatim, which goes
    /// to the system as it is. The folder's name is `a`, a NUL and `b`.
    #[cfg(windows)]
    fn destinations_with_a_nul_in_a_parent(directory: &Path) -> [(&'static str, PathBuf); 2] {
        use std::os::windows::ffi::OsStringExt as _;

        let name = std::ffi::OsString::from_wide(&[u16::from(b'a'), 0, u16::from(b'b')]);
        let plain = directory.join(name).join("file");
        let verbatim = PathBuf::from(format!(r"\\?\{}", plain.display()));
        [("plain", plain), ("verbatim", verbatim)]
    }

    /// What a write to a destination whose parent holds a NUL does, in each spelling: its result,
    /// and the names that stand in the folder it was meant for afterwards. The system reads a name
    /// only as far as its first NUL, so a name that is not refused makes the part before it: here
    /// a file `a`.
    #[cfg(windows)]
    fn writes_to_a_nul_in_a_parent(
        write: fn(&Path, &[u8]) -> Result<()>,
    ) -> Vec<(&'static str, Result<()>, Vec<String>)> {
        let directory = Inheriting::new("nul-in-a-parent");
        destinations_with_a_nul_in_a_parent(&directory.0)
            .into_iter()
            .map(|(spelling, destination)| {
                let written = write(&destination, b"content");
                (spelling, written, names_in(&directory.0))
            })
            .collect()
    }

    /// The replacing writer refuses a destination whose parent holds a NUL and makes nothing.
    #[cfg(windows)]
    #[test]
    fn the_replacing_writer_refuses_a_nul_in_a_parent_and_makes_nothing() {
        for (spelling, written, names) in writes_to_a_nul_in_a_parent(write_owner_only_file) {
            assert!(
                written.is_err(),
                "a {spelling} name with a NUL in a parent is refused: {written:?}"
            );
            assert_eq!(
                names,
                Vec::<String>::new(),
                "{spelling}: nothing is made in the folder, not even the part of the name before the NUL"
            );
        }
    }

    /// The creating writer refuses a destination whose parent holds a NUL and makes nothing.
    #[cfg(windows)]
    #[test]
    fn the_creating_writer_refuses_a_nul_in_a_parent_and_makes_nothing() {
        for (spelling, written, names) in writes_to_a_nul_in_a_parent(create_new_owner_only_file) {
            assert!(
                written.is_err(),
                "a {spelling} name with a NUL in a parent is refused: {written:?}"
            );
            assert_eq!(
                names,
                Vec::<String>::new(),
                "{spelling}: nothing is made in the folder, not even the part of the name before the NUL"
            );
        }
    }

    /// The directory writer refuses a destination whose parent holds a NUL and makes nothing.
    #[cfg(windows)]
    #[test]
    fn the_directory_writer_refuses_a_nul_in_a_parent_and_makes_nothing() {
        let directory = Inheriting::new("nul-in-a-parent-directory");
        for (spelling, destination) in destinations_with_a_nul_in_a_parent(&directory.0) {
            let made = windows::create_directory_with_list(&destination, "D:P(A;;GA;;;OW)");
            assert_eq!(
                names_in(&directory.0),
                Vec::<String>::new(),
                "{spelling}: nothing is made in the folder, not even the part of the name before the NUL"
            );
            assert!(
                made.is_err(),
                "a {spelling} name with a NUL in a parent is refused: {made:?}"
            );
        }
    }

    /// The length of the folder in the two cases that follow. The destination in it is 245
    /// characters long, below the limit that a call without the verbatim prefix keeps. The
    /// temporary name a writer makes beside it is 37 characters or more, so it is past the limit.
    #[cfg(windows)]
    const LONG_FOLDER_LENGTH: usize = 240;

    /// What a write to a destination below the short path limit, whose temporary name is past it,
    /// does: its result, what the destination holds afterwards, and the names that stand beside
    /// the destination.
    #[cfg(windows)]
    fn write_where_only_the_temporary_name_is_past_the_limit(
        write: fn(&Path, &[u8]) -> Result<()>,
    ) -> (Result<()>, Vec<u8>, Vec<String>) {
        use std::os::windows::ffi::OsStrExt as _;

        let directory = Inheriting::new("long-temporary-name");
        let used = directory.0.as_os_str().encode_wide().count() + 1;
        let name = "d".repeat(
            LONG_FOLDER_LENGTH
                .checked_sub(used)
                .filter(|length| (1..=255).contains(length))
                .expect("the temporary folder leaves room for a name that gives the length"),
        );
        let folder = directory.0.join(name);
        std::fs::create_dir(&folder).expect("the long folder");
        let destination = folder.join("file");
        assert_eq!(
            destination.as_os_str().encode_wide().count(),
            LONG_FOLDER_LENGTH + 5,
            "the destination is the length the case is made for"
        );
        let written = write(&destination, b"whole");
        let held = std::fs::read(&destination).unwrap_or_default();
        (written, held, names_in(&folder))
    }

    /// The replacing writer writes whole where only its temporary name is past the short limit.
    #[cfg(windows)]
    #[test]
    fn the_replacing_writer_publishes_where_only_its_temporary_name_is_past_the_limit() {
        let (written, held, left) =
            write_where_only_the_temporary_name_is_past_the_limit(write_owner_only_file);
        assert!(
            written.is_ok(),
            "the write is made where its temporary name is past the limit and the destination is not: {written:?}"
        );
        assert_eq!(held, b"whole", "the destination holds what was written");
        assert_eq!(
            left,
            vec!["file".to_owned()],
            "nothing is left beside the destination"
        );
    }

    /// The creating writer writes whole where only its temporary name is past the short limit.
    #[cfg(windows)]
    #[test]
    fn the_creating_writer_publishes_where_only_its_temporary_name_is_past_the_limit() {
        let (written, held, left) =
            write_where_only_the_temporary_name_is_past_the_limit(create_new_owner_only_file);
        assert!(
            written.is_ok(),
            "the write is made where its temporary name is past the limit and the destination is not: {written:?}"
        );
        assert_eq!(held, b"whole", "the destination holds what was written");
        assert_eq!(
            left,
            vec!["file".to_owned()],
            "nothing is left beside the destination"
        );
    }

    /// The variable that names the folder in which the two cases below meet.
    #[cfg(windows)]
    const TWO_TOKENS_FOLDER: &str = "KR_TWO_TOKENS_FOLDER";

    /// The integrity level of this process's token, as the system's own tool reports it: an
    /// administrator's elevated token runs at the high level, and the same account's ordinary token
    /// at the medium one.
    #[cfg(windows)]
    fn token_level() -> &'static str {
        let groups = run(
            "whoami.exe",
            &[
                "/groups".as_ref(),
                "/fo".as_ref(),
                "csv".as_ref(),
                "/nh".as_ref(),
            ],
        );
        if groups.contains("S-1-16-12288") {
            "high"
        } else if groups.contains("S-1-16-8192") {
            "medium"
        } else {
            "other"
        }
    }

    /// The folder, under the temporary directory of the account that runs the case, that the
    /// variable [`TWO_TOKENS_FOLDER`] names. Both tokens of one account reach the same one.
    #[cfg(windows)]
    fn two_tokens_folder() -> PathBuf {
        let name = std::env::var(TWO_TOKENS_FOLDER)
            .unwrap_or_else(|_| panic!("{TWO_TOKENS_FOLDER} names the folder the cases meet in"));
        assert!(
            !name.is_empty() && !name.contains(['\\', '/', ':']),
            "{TWO_TOKENS_FOLDER} is one folder name: {name}"
        );
        std::env::temp_dir().join(name)
    }

    /// The first of two cases that run by name (`--ignored --exact`), one after the other, where an
    /// account that is an administrator is disposable. It needs that account's ELEVATED token, and
    /// asserts so before it does anything, so a run under the ordinary token does not pass. An
    /// elevated token owns what it makes as the administrators group unless an owner is named, so
    /// the file the writer makes here must carry the access of a file made beside it with the
    /// owner-only descriptor spelled out, the account as its owner. The folder stays for the next
    /// case.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs the elevated token of an administrator account that is disposable; run by name before the case that follows"]
    fn an_elevated_token_writes_a_first_file_that_names_its_account_as_the_owner() {
        assert_eq!(
            token_level(),
            "high",
            "this case counts only under an elevated token"
        );
        let folder = two_tokens_folder();
        std::fs::create_dir(&folder).expect("the folder the two cases meet in is new");
        let expected = access(&described_file(
            &folder,
            "expected-elevated",
            &the_owner_only_descriptor(&this_account()),
        ));
        let file = folder.join("file");
        let written = write_owner_only_file(&file, b"first");
        assert!(written.is_ok(), "the elevated write: {written:?}");
        assert_eq!(access(&file), expected, "the file an elevated token wrote");
    }

    /// The second of the two cases, run by name under the ORDINARY token of the same account, after
    /// the first. It has never passed: it needs a session whose token is of medium integrity, and
    /// no test host of the project gives one today. It asserts that token first, so a run under
    /// the elevated one does not pass. The
    /// file the elevated token wrote names the account as its owner, so the ordinary reader accepts
    /// it, and the ordinary writer replaces it, over the old file, and writes a new one beside it.
    #[cfg(windows)]
    #[test]
    #[ignore = "has never passed: needs a session whose token is of medium integrity, and no test host of the project gives one today; run by name after the previous case"]
    fn an_ordinary_token_reads_and_replaces_the_file_an_elevated_token_of_its_account_made() {
        assert_eq!(
            token_level(),
            "medium",
            "this case counts only under an ordinary token"
        );
        let folder = two_tokens_folder();
        let file = folder.join("file");
        let expected = access(&described_file(
            &folder,
            "expected-ordinary",
            &the_owner_only_descriptor(&this_account()),
        ));
        assert_eq!(
            access(&file),
            expected,
            "the file the elevated token wrote names this account as its owner"
        );
        let read = read_owner_only_file(&file, 64);
        assert_eq!(
            read.as_ref().ok(),
            Some(&Some(b"first".to_vec())),
            "the ordinary read of the old file: {read:?}"
        );
        let replaced = write_owner_only_file(&file, b"second");
        assert!(replaced.is_ok(), "the ordinary replacement: {replaced:?}");
        let read = read_owner_only_file(&file, 64);
        assert_eq!(
            read.as_ref().ok(),
            Some(&Some(b"second".to_vec())),
            "the read after the replacement: {read:?}"
        );
        assert_eq!(access(&file), expected, "after the replacement");
        let beside = folder.join("beside");
        let created = create_new_owner_only_file(&beside, b"third");
        assert!(created.is_ok(), "the ordinary creation: {created:?}");
        assert_eq!(access(&beside), expected, "the file made beside it");
    }

    /// Two files made in one directory have the same access, which records nothing set on either
    /// file and is owned by the account this process gives new files: what a replacement made
    /// beside a document carries.
    #[cfg(windows)]
    #[test]
    fn two_files_made_in_one_directory_have_the_same_access() {
        let directory = Inheriting::new("same");
        let first = access(&directory.file("first"));
        let second = access(&directory.file("second"));
        assert_eq!(first, second);
        assert!(first.records_nothing_set_here(), "{first:?}");
        assert!(first.is_owned_as_new_files_are().expect("the token"));
    }

    /// An entry set on the file itself, a list protected from its directory, and another owner
    /// each make a file's access another than a new file's beside it, and each is told apart from
    /// a file the directory made; the control is a sibling left as it was made.
    #[cfg(windows)]
    #[test]
    fn an_entry_set_here_a_protected_list_or_another_owner_is_another_access() {
        let directory = Inheriting::new("changed");
        let made = access(&directory.file("control"));
        let granted = directory.file("granted");
        run(
            "icacls.exe",
            &[
                granted.as_os_str(),
                "/grant".as_ref(),
                "*S-1-1-0:(R)".as_ref(),
            ],
        );
        let protected = directory.file("protected");
        run(
            "icacls.exe",
            &[protected.as_os_str(), "/inheritance:d".as_ref()],
        );
        let owned = directory.file("owned");
        run(
            "icacls.exe",
            &[
                owned.as_os_str(),
                "/setowner".as_ref(),
                "*S-1-5-18".as_ref(),
            ],
        );

        let granted = access(&granted);
        let protected = access(&protected);
        let owned = access(&owned);
        for (what, changed) in [
            ("an explicit entry", &granted),
            ("a protected list", &protected),
            ("another owner", &owned),
        ] {
            assert_ne!(changed, &made, "{what}");
        }
        assert!(!granted.records_nothing_set_here(), "{granted:?}");
        assert!(!protected.records_nothing_set_here(), "{protected:?}");
        assert!(
            owned.records_nothing_set_here(),
            "only its owner changed: {owned:?}"
        );
        assert!(!owned.is_owned_as_new_files_are().expect("the token"));
        assert!(made.is_owned_as_new_files_are().expect("the token"));
        assert_eq!(access(&directory.file("again")), made, "the control holds");
    }

    /// A file whose directory passes one entry fewer has another access than one whose directory
    /// passes it, though neither records anything set on the file itself.
    #[cfg(windows)]
    #[test]
    fn a_file_whose_directory_passes_one_entry_fewer_has_another_access() {
        let fewer = Inheriting::new("fewer");
        let more = Inheriting::new("more");
        run(
            "icacls.exe",
            &[
                more.0.as_os_str(),
                "/grant".as_ref(),
                "*S-1-1-0:(OI)(R)".as_ref(),
            ],
        );
        let without = access(&fewer.file("without"));
        let with = access(&more.file("with"));
        assert_ne!(without, with);
        assert!(without.records_nothing_set_here() && with.records_nothing_set_here());
        assert_eq!(access(&fewer.file("control")), without);
    }

    /// Entries are read in their order and with their rights, a generic right as the file rights
    /// it stands for; a file with no list reads as one, and one whose list is empty cannot be
    /// read at all.
    #[cfg(windows)]
    #[test]
    fn order_rights_and_an_absent_list_are_read_as_they_are() {
        let directory = Inheriting::new("described");
        // The deny names writing the contents alone, so that neither order keeps this process from
        // opening the file to read it.
        let allow_deny = "D:P(A;;FR;;;WD)(D;;0x2;;;WD)";
        let first = access(&directory.described("allow-deny", allow_deny));
        assert_eq!(
            access(&directory.described("allow-deny-again", allow_deny)),
            first,
            "the same descriptor reads the same"
        );
        assert_ne!(
            access(&directory.described("deny-allow", "D:P(D;;0x2;;;WD)(A;;FR;;;WD)")),
            first,
            "entries in another order"
        );
        let all = access(&directory.described("all", "D:P(A;;FA;;;WD)"));
        assert_ne!(
            access(&directory.described("read", "D:P(A;;FR;;;WD)")),
            all,
            "other rights"
        );
        assert_eq!(
            access(&directory.described("generic", "D:P(A;;GA;;;WD)")),
            all,
            "a generic right reads as the rights it stands for"
        );
        let absent = access(&directory.described("no-list", "D:NO_ACCESS_CONTROL"));
        assert_ne!(
            absent, all,
            "no list is not read as one that grants everything"
        );
        assert!(!absent.records_nothing_set_here());
        assert_eq!(
            access(&directory.described("no-list-again", "D:NO_ACCESS_CONTROL")),
            absent,
            "the same absent list reads the same"
        );
        // Where there is no list, whether the descriptor records inheritance is read and compared
        // too. Neither way of making such a file tried here kept that bit: creation works it out
        // itself, and the older call that sets a list dropped it. The library's own unit cases
        // read it from a descriptor built for them and compare it.
        assert_ne!(
            access(&directory.described("no-list-protected", "D:PNO_ACCESS_CONTROL")),
            absent,
            "an absent list protected from its directory"
        );
        // An empty list grants nothing, not even the synchronisation every open of a file asks
        // for, so its owner cannot open it to read its descriptor: a read that failed, never a
        // file read as having no list.
        let empty = FileAccess::of(&directory.described("empty-list", "D:P"))
            .expect_err("a file whose list grants nothing cannot be opened");
        assert!(
            matches!(empty, AccessListRefusal::Unreadable(_)),
            "{empty:?}"
        );
    }

    /// A mandatory label is read with its policy: one that forbids reading up is another access
    /// than none, and than one that forbids only writing up; a label set on a file its directory
    /// made is another access than its sibling's.
    #[cfg(windows)]
    #[test]
    fn a_label_is_read_with_the_policy_it_sets() {
        let directory = Inheriting::new("labelled");
        let unlabelled = access(&directory.described("unlabelled", "D:P(A;;FA;;;WD)"));
        let no_read_up = "D:P(A;;FA;;;WD)S:(ML;;NRNW;;;ME)";
        let reading = access(&directory.described("no-read-up", no_read_up));
        assert_ne!(reading, unlabelled);
        assert_eq!(
            access(&directory.described("no-read-up-again", no_read_up)),
            reading
        );
        assert_ne!(
            access(&directory.described("no-write-up", "D:P(A;;FA;;;WD)S:(ML;;NW;;;ME)")),
            reading,
            "another policy"
        );
        let made = access(&directory.file("made"));
        let relabelled = directory.file("relabelled");
        run(
            "icacls.exe",
            &[
                relabelled.as_os_str(),
                "/setintegritylevel".as_ref(),
                "L".as_ref(),
            ],
        );
        assert_ne!(access(&relabelled), made, "a label set on the file");
        assert_eq!(access(&directory.file("sibling")), made, "the control");
    }

    /// Controls this host does not evaluate are refused rather than read: a conditional entry, a
    /// resource attribute and encryption. Beside each, a file without it reads.
    #[cfg(windows)]
    #[test]
    fn controls_this_host_does_not_evaluate_are_refused() {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ENCRYPTED;

        let directory = Inheriting::new("refused");
        access(&directory.described("plain", "D:P(A;;FR;;;WD)(A;;FA;;;OW)"));
        let conditional = directory.described(
            "conditional",
            "D:P(XA;;FR;;;WD;(@User.Title==\"PM\"))(A;;FA;;;OW)",
        );
        let attribute = directory.described(
            "attribute",
            "D:P(A;;FR;;;WD)(A;;FA;;;OW)S:(RA;;;;;WD;(\"Secrecy\",TU,0x0,3))",
        );
        let encrypted = directory.file("encrypted");
        access(&directory.file("unencrypted"));
        run(
            "cipher.exe",
            &["/e".as_ref(), "/a".as_ref(), encrypted.as_os_str()],
        );
        assert_ne!(
            std::fs::metadata(&encrypted)
                .expect("reads the attributes")
                .file_attributes()
                & FILE_ATTRIBUTE_ENCRYPTED,
            0,
            "the file is encrypted"
        );
        for (what, path) in [
            ("a conditional entry", &conditional),
            ("a resource attribute", &attribute),
            ("encryption", &encrypted),
        ] {
            let refused = FileAccess::of(path).expect_err(what);
            assert!(
                matches!(refused, AccessListRefusal::Policy(_)),
                "{what}: {refused:?}"
            );
        }
    }

    /// A file whose owner may not read its descriptor is a read that failed, never a file with
    /// nothing in its lists; beside it, a file whose owner may read everything reads.
    #[cfg(windows)]
    #[test]
    fn a_descriptor_that_cannot_be_read_is_unreadable() {
        let directory = Inheriting::new("unreadable");
        access(&directory.described("readable", "D:P(A;;FA;;;OW)"));
        // The owner's own entry grants reading its contents and nothing else, which takes away
        // the reading of its descriptor an owner otherwise has.
        let unreadable = directory.described("unreadable", "D:P(A;;0x1;;;OW)");
        let refused = FileAccess::of(&unreadable).expect_err("the descriptor cannot be read");
        assert!(
            matches!(refused, AccessListRefusal::Unreadable(_)),
            "{refused:?}"
        );
    }

    /// A file that inherited its list before its directory's list changed without the change
    /// reaching it has another access than a file made there afterwards, though neither records
    /// anything set on the file itself: what reading a document alone cannot see, and what
    /// comparing the replacement with it does.
    #[cfg(windows)]
    #[test]
    fn a_file_that_inherited_before_its_directory_changed_differs_from_a_new_one() {
        let directory = Inheriting::new("unpropagated");
        let old = directory.file("old");
        let before = access(&old);
        assert_eq!(access(&directory.file("sibling")), before, "the control");
        set_list_without_propagation(
            &directory.0,
            "D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICIIO;FA;;;CO)(A;OICI;0x1200a9;;;WD)",
        )
        .expect("the directory's list changes and nothing inside it does");
        assert_eq!(access(&old), before, "the file inside kept its list");
        let new = access(&directory.file("new"));
        assert_ne!(new, before);
        assert!(new.records_nothing_set_here() && before.records_nothing_set_here());
    }

    /// A path through a junction is flushed to where the junction leads.
    #[cfg(windows)]
    #[test]
    fn a_path_is_flushed_through_a_junction_to_its_end() {
        let root = temporary_root("flush-junction");
        let target = root.join("elsewhere");
        std::fs::create_dir(&target).expect("a directory to link to");
        let link = root.join("linked");
        // A junction needs no privilege to make, unlike a symbolic link.
        run(
            "cmd.exe",
            &[
                "/d".as_ref(),
                "/c".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                link.as_os_str(),
                target.as_os_str(),
            ],
        );
        let store = link.join("store").join("inner");
        std::fs::create_dir_all(&store).expect("the levels, through the junction");
        flush_path_names(&store).expect("every name on the way is flushed");
        assert!(
            target.join("store").join("inner").is_dir(),
            "the levels are where the junction leads"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A directory on the way that belongs to the system, and that this account may reach through
    /// and may not add to or open, is passed over when its flush fails with either of the two
    /// failures given here, as `/data` is on Android: an application may not open it, and it holds
    /// no name the application made. The same two failures are reported for a directory this
    /// account owns, because a name in it is this account's own. [`kr_flush::may_pass_over`] says
    /// which other failures are passed over, and where.
    #[cfg(unix)]
    #[test]
    fn the_walk_passes_over_a_system_directory_it_may_not_add_to_and_reports_one_of_its_own() {
        use std::os::unix::fs::MetadataExt as _;

        // The root of the filesystem belongs to the system account for everyone but that account.
        let system = Path::new("/");
        if std::fs::metadata(system).expect("the root").uid() == current_uid()
            || rustix::fs::access(system, rustix::fs::Access::WRITE_OK).is_ok()
        {
            return;
        }
        let root = temporary_root("flush-walk");
        // As the walk reaches it: through every link on the way, which a temporary directory is
        // under on macOS.
        let own = std::fs::canonicalize(&root).expect("the directory as the walk reaches it");
        let store = own.join("store");
        std::fs::create_dir_all(&store).expect("the store's directory");
        let failures = || {
            [
                std::io::Error::from(std::io::ErrorKind::PermissionDenied),
                std::io::Error::other("the device did not answer"),
            ]
        };

        for failure in failures() {
            let kind = failure.kind();
            let asked = std::cell::RefCell::new(Vec::new());
            let resolved = walk_path_names(&store, &|holder: &Path| {
                asked.borrow_mut().push(holder.to_path_buf());
                if holder == system {
                    Err(std::io::Error::new(kind, "refused"))
                } else {
                    Ok(())
                }
            })
            .expect("the system's directory, whatever its failure, is passed over");
            assert_eq!(resolved, store);
            let asked = asked.into_inner();
            assert!(asked.iter().any(|holder| holder == system), "{asked:?}");
            assert!(
                asked.iter().any(|holder| holder == &own),
                "and the directory this account owns was flushed after it: {asked:?}"
            );
        }

        for failure in failures() {
            let kind = failure.kind();
            let own_failed = walk_path_names(&store, &|holder: &Path| {
                if holder == own {
                    Err(std::io::Error::new(kind, "refused"))
                } else {
                    Ok(())
                }
            });
            assert!(
                own_failed.is_err_and(|error| error.kind() == kind),
                "the failure to flush a directory this account owns is the answer, {kind:?}"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// The walk passes over a directory whose flush is refused for want of the right, and reports
    /// every other failure.
    #[cfg(windows)]
    #[test]
    fn the_walk_passes_over_a_directory_refused_for_want_of_the_right_and_reports_anything_else() {
        // Whether this account is refused a directory is a matter of the directory's list and of
        // the privileges the account holds, which override the list for an account that has them
        // turned on. So the refusal is given to the walk here rather than asked of a list: what is
        // under test is what the walk makes of it.
        let root = temporary_root("flush-walk");
        let refused = std::path::absolute(root.join("refused")).expect("an absolute path");
        let store = refused.join("store");
        std::fs::create_dir_all(&store).expect("two levels");
        let asked = std::cell::RefCell::new(Vec::new());
        let resolved = walk_path_names(&store, &|holder: &Path| {
            asked.borrow_mut().push(holder.to_path_buf());
            if holder == refused {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        })
        .expect("a directory refused for want of the right is passed over");
        assert_eq!(resolved, store, "the walk reaches the directory at the end");
        let asked = asked.into_inner();
        assert!(
            asked.contains(&refused),
            "the refused directory was asked: {asked:?}"
        );
        let above = std::path::absolute(&root).expect("an absolute path");
        assert!(
            asked.contains(&above),
            "and the directory above it was flushed: {asked:?}"
        );

        // Any other failure is reported.
        let failed = walk_path_names(&store, &|holder: &Path| {
            if holder == refused {
                Err(std::io::Error::other("the device did not answer"))
            } else {
                Ok(())
            }
        });
        assert!(
            failed.is_err_and(|error| error.kind() == std::io::ErrorKind::Other),
            "a failure that is not a refusal is the answer"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-26.13: on Windows the question is asked of the file's access-control list: a
    /// configuration file that the Everyone group may write is refused with the list's reason, and a
    /// file only its owner may reach is accepted. `WD` is the Everyone group and `OW` the owner.
    #[cfg(windows)]
    #[test]
    fn a_configuration_file_another_account_may_write_is_refused_on_windows() {
        use kr_protocol::hostinfo::configuration::FileRefusal;

        let root = temporary_root("configuration-list");
        let wide = root.join("wide.json");
        create_file_with_descriptor(&wide, "D:P(A;;GA;;;OW)(A;;GA;;;WD)")
            .expect("a file everyone may write");
        let file = std::fs::File::open(&wide).expect("opened");
        assert!(
            matches!(
                check_configuration_file(&file),
                Err(FileRefusal::AccessList(ref detail)) if detail.contains("grants access to")
            ),
            "{:?}",
            check_configuration_file(&file)
        );
        let narrow = root.join("narrow.json");
        create_file_with_descriptor(&narrow, "D:P(A;;GA;;;OW)").expect("an owner-only file");
        let file = std::fs::File::open(&narrow).expect("opened");
        assert_eq!(check_configuration_file(&file), Ok(()), "the control");
        std::fs::remove_dir_all(&root).ok();
    }

    /// KR-REQ-26.13: on Windows a configuration file that another account owns is refused, though
    /// its list names nobody this machine does not already trust, and the host's reader returns none
    /// of its contents; a file this account made with the same list is read. The local system
    /// account owns the refused file: it is an account this process could not have created a file as,
    /// and the list still grants the Administrators group, which is how this account opens it to be
    /// asked. `OW` is the owner and `BA` the Administrators group.
    #[cfg(windows)]
    #[test]
    fn a_configuration_file_another_account_owns_is_refused_on_windows() {
        use kr_protocol::hostinfo::configuration::{FileRefusal, read_file};

        let root = temporary_root("configuration-owner");
        let list = "D:P(A;;GA;;;OW)(A;;GA;;;BA)";
        let own = root.join("own.json");
        create_file_with_descriptor(&own, list).expect("a file this account made");
        std::fs::write(&own, b"{}").expect("its contents");
        let theirs = root.join("theirs.json");
        create_file_with_descriptor(&theirs, list).expect("a file with the same list");
        std::fs::write(&theirs, b"{}").expect("its contents");
        run(
            "icacls.exe",
            &[
                theirs.as_os_str(),
                "/setowner".as_ref(),
                "*S-1-5-18".as_ref(),
            ],
        );

        let file = std::fs::File::open(&own).expect("opened");
        assert_eq!(
            check_configuration_file(&file),
            Ok(()),
            "the control: a file this account made"
        );
        let file = std::fs::File::open(&theirs).expect("opened");
        assert!(
            matches!(
                check_configuration_file(&file),
                Err(FileRefusal::AccessList(ref detail))
                    if detail.contains("belongs to")
                        && detail.contains("this host runs as another account")
            ),
            "{:?}",
            check_configuration_file(&file)
        );

        // The host's reader asks the same question of the handle it opened, before it reads.
        assert_eq!(
            read_file(&own, 1024, check_configuration_file).expect("a file of this account's"),
            Some(b"{}".to_vec()),
            "the control is read"
        );
        let refused = read_file(&theirs, 1024, check_configuration_file)
            .expect_err("a file of another account's");
        assert!(
            refused
                .as_str()
                .contains("refused by its access-control list"),
            "{refused}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The names in a directory, in order.
    fn names_in(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("the directory is read")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// A write that names its temporary file after the file leaves what a stop in the middle of it
    /// would leave where the next start and a clear of the file can find it: exactly the names the
    /// write makes are removed, and no other file in the directory is.
    #[test]
    fn a_named_temporary_file_is_found_by_the_name_of_its_file_and_no_other_is() {
        let directory = std::env::temp_dir().join(format!("kr-named-{}", crate::new_uuid()));
        std::fs::create_dir(&directory).expect("a directory");
        let list = directory.join("restore");

        write_owner_only_file_with_named_temporary(&list, b"one").expect("written");
        write_owner_only_file_with_named_temporary(&list, b"two").expect("written again");
        assert_eq!(std::fs::read(&list).expect("read"), b"two");
        assert_eq!(
            names_in(&directory),
            ["restore"],
            "a write that ends leaves no temporary file"
        );

        // What a stop between the flush and the rename leaves is a file at a name that the write
        // makes. Two of them, so that the removal is shown to go on after the first.
        let left = [named_temporary(&list), named_temporary(&list)];
        for temporary in &left {
            assert_eq!(temporary.parent(), Some(directory.as_path()));
            std::fs::write(temporary, b"the list that was being written").expect("planted");
        }
        // What is not the file's own: the temporary file of a writer that names none, the named
        // temporary file of another file, a name that is not an identifier, the same name with
        // more after it or without the dot, and a folder at a name that the write makes.
        let others = [
            unnamed_temporary(&list),
            directory.join(format!(".other.{}.tmp", crate::new_uuid())),
            directory.join(".restore.notes.tmp"),
            directory.join(format!(".restore.{}.tmp.bak", crate::new_uuid())),
            directory.join(format!("restore.{}.tmp", crate::new_uuid())),
        ];
        for other in &others {
            std::fs::write(other, b"not the list's").expect("planted");
        }
        let folder = named_temporary(&list);
        std::fs::create_dir(&folder).expect("a folder at a name the write makes");

        remove_named_temporaries(&list).expect("removed");

        for temporary in &left {
            assert!(!temporary.exists(), "{}", temporary.display());
        }
        for other in &others {
            assert!(other.exists(), "{} stays", other.display());
        }
        assert!(folder.is_dir(), "a folder is not removed");
        assert_eq!(
            std::fs::read(&list).expect("read"),
            b"two",
            "the file stays"
        );

        // A directory that is not there has none.
        std::fs::remove_dir_all(&directory).expect("removed");
        remove_named_temporaries(&list).expect("no directory, nothing to remove");
    }
}
