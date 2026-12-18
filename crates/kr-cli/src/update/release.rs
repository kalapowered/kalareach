//! What makes a release one this host installs, and putting one into the store.
//!
//! A release is taken in only whole and checked, in this order: its files are written where
//! nothing runs them, under the store's `staging/`, each read once and its digest taken as it is
//! written; its manifest is checked against the update channel's root, a threshold of the release
//! keys that root names having signed it; every file it lists is there with its length and digest,
//! and nothing it does not list is; it is for this system; it lists every program a host needs;
//! and only then is it made read-only, flushed, and renamed into `versions/` in one step. Nothing
//! a release carries is trusted before its manifest is, and nothing of it is used until it is all
//! there.
//!
//! An archive is refused at the first entry that could put something outside the release or be
//! something other than a file: a link, a device, a path that is absolute or climbs out of the
//! archive's one top directory. What the archive says about a file's mode or owner is not read:
//! a file is a program when the manifest says it is. A release is a `.tar.gz` where the system
//! has symbolic links, and a `.zip` on Windows, where the archive is read by the update module's
//! `archive` module, which only a Windows build has, under bounds of its own, since it is parsed
//! before any signature is checked.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::io::Write as _;
#[cfg(unix)]
use std::path::Component;
use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::scalars::Digest256;
#[cfg(unix)]
use kr_protocol::update::FileMode;
use kr_protocol::update::{
    FloorSystem, FloorVersion, MANIFEST_FILE, MAX_MANIFEST_LEN, ReleaseManifest,
};
use sha2::Digest as _;

use crate::error::{CliError, Result};

/// Where a release keeps the update channel's root, relative to its directory.
pub const CHANNEL_ROOT: &str = "share/update-root.json";

/// The largest channel root this host reads.
const MAX_ROOT_LEN: u64 = 1024 * 1024;

/// What is left free on a filesystem a release is written to, beyond the release itself.
const SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// The target this build is for, as a release's manifest names it.
#[must_use]
pub const fn this_target() -> &'static str {
    if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(
        target_arch = "aarch64",
        target_os = "linux",
        target_env = "gnu"
    )) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "gnu"
    )) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "windows")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unsupported"
    }
}

/// The update channel's root a release carries: The Update Framework's root metadata, which names
/// the keys of each role and how many of each must sign.
pub struct ChannelRoot {
    signed: tough::schema::Signed<tough::schema::Root>,
}

impl ChannelRoot {
    /// Reads the root a release directory carries, and checks it against itself: a threshold of the
    /// root keys it names signed it. `None` when the release carries no root.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the root cannot be read, is not root metadata, gives one key to two
    /// roles, names one key under two identifiers in a role or a key that is not an Ed25519 key of
    /// 32 bytes, has no root role, lists the signature of one key twice, holds a number that a
    /// signed document cannot hold, or is not signed by its own root keys.
    pub fn read(release: &Path) -> Result<Option<Self>> {
        let path = release.join(CHANNEL_ROOT);
        let bytes = match read_bounded(&path, MAX_ROOT_LEN) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(CliError::Other(shown!(
                    "the update channel's root at {} could not be read: {}",
                    Shown::root(&path),
                    Shown::io(&error)
                )));
            }
        };
        let signed: tough::schema::Signed<tough::schema::Root> = serde_json::from_slice(&bytes)
            .map_err(|error| {
                CliError::Other(shown!(
                    "the update channel's root at {} is not root metadata: {}",
                    Shown::root(&path),
                    Shown::json(&error)
                ))
            })?;
        kr_release::verify_root_itself(&signed).map_err(|error| {
            CliError::Other(match error {
                kr_release::VerifyError::SharedKey { .. } => shown!(
                    "the update channel's root at {} gives one key to two roles: a root made by \
                     an older `kr-release dev-keys` does, and a host that holds one is installed \
                     again in a new store, from a release made again",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::ReusedKey { .. } => shown!(
                    "the update channel's root at {} names one key under two identifiers for one \
                     role",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::UnsupportedKey { .. } => shown!(
                    "the update channel's root at {} names a key that is not an Ed25519 key of 32 \
                     bytes",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::DuplicateSignature => shown!(
                    "the update channel's root at {} lists the signature of one key twice",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::MissingRole { .. } => shown!(
                    "the update channel's root at {} has no root role, so it names no keys that \
                     sign it",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::NoCanonicalForm(_) => shown!(
                    "the update channel's root at {} holds a number that a signed document cannot \
                     hold: one written with a fraction or an exponent, a negative zero, or a whole \
                     number outside the 64-bit range",
                    Shown::root(&path)
                ),
                kr_release::VerifyError::Threshold | kr_release::VerifyError::Document(_) => {
                    shown!(
                        "the update channel's root at {} is not signed by the root keys it names",
                        Shown::root(&path)
                    )
                }
            })
        })?;
        Ok(Some(Self { signed }))
    }

    /// Takes a root the store kept, and checks it against itself as a release's is checked.
    ///
    /// # Errors
    ///
    /// Returns a refusal when it gives one key to two roles, names one key under two identifiers in
    /// a role or a key that is not an Ed25519 key of 32 bytes, has no root role, lists the
    /// signature of one key twice, holds a number that a signed document cannot hold, or is not
    /// signed by its own root keys.
    pub fn kept(signed: tough::schema::Signed<tough::schema::Root>) -> Result<Self> {
        kr_release::verify_root_itself(&signed).map_err(|error| {
            CliError::Other(Shown::said(match error {
                kr_release::VerifyError::SharedKey { .. } => {
                    "the update channel's root this host kept gives one key to two roles: a root \
                     made by an older `kr-release dev-keys` does, so a host that holds one is \
                     installed again in a new store, from a release made again"
                }
                kr_release::VerifyError::ReusedKey { .. } => {
                    "the update channel's root this host kept names one key under two identifiers \
                     for one role"
                }
                kr_release::VerifyError::UnsupportedKey { .. } => {
                    "the update channel's root this host kept names a key that is not an Ed25519 \
                     key of 32 bytes"
                }
                kr_release::VerifyError::DuplicateSignature => {
                    "the update channel's root this host kept lists the signature of one key twice"
                }
                kr_release::VerifyError::MissingRole { .. } => {
                    "the update channel's root this host kept has no root role, so it names no \
                     keys that sign it"
                }
                kr_release::VerifyError::NoCanonicalForm(_) => {
                    "the update channel's root this host kept holds a number that a signed \
                     document cannot hold: one written with a fraction or an exponent, a negative \
                     zero, or a whole number outside the 64-bit range"
                }
                kr_release::VerifyError::Threshold | kr_release::VerifyError::Document(_) => {
                    "the update channel's root this host kept is not signed by the root keys it \
                     names"
                }
            }))
        })?;
        Ok(Self { signed })
    }

    /// The root as the store keeps it.
    #[must_use]
    pub fn to_kept(&self) -> tough::schema::Signed<tough::schema::Root> {
        self.signed.clone()
    }

    /// The root's version.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.signed.signed.version.get()
    }

    /// Whether `other` is this very root.
    #[must_use]
    pub fn is(&self, other: &Self) -> bool {
        self.signed == other.signed
    }

    /// Checks that `next`, the root a release carries, is this root or the one that follows it:
    /// the next version, signed by a threshold of this root's root keys as well as its own.
    ///
    /// # Errors
    ///
    /// Returns a refusal naming what does not follow.
    pub fn admits_successor(&self, next: &Self) -> Result<()> {
        if next.signed == self.signed {
            return Ok(());
        }
        let this_version = self.signed.signed.version.get();
        let next_version = next.signed.signed.version.get();
        if next_version != this_version.saturating_add(1) {
            return Err(CliError::Other(shown!(
                "the release carries update channel root version {}, and this host trusts version \
                 {}: a release carries this host's root or the one that follows it",
                next_version,
                this_version
            )));
        }
        kr_release::verify_root_by(&self.signed.signed, &next.signed).map_err(|error| {
            CliError::Other(Shown::said(match error {
                kr_release::VerifyError::SharedKey { .. } => {
                    "the release's update channel root, or the one this host trusts, gives one key \
                     to two roles: a root made by an older `kr-release dev-keys` does, and a host \
                     that holds one is installed again in a new store, from a release made again"
                }
                _ => {
                    "the release's update channel root is not signed by the root keys this host \
                     trusts"
                }
            }))
        })
    }

    /// Reads a release's `release.json` and checks it: a threshold of the keys this root names for
    /// its targets role signed the manifest, and the manifest lists files and stores a host can take.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the document is not a signed manifest, lists the signature of one key
    /// twice or holds a number that a signed document cannot hold, the root has no targets role, or
    /// the signatures do not reach the threshold.
    pub fn verify(&self, document: &[u8]) -> Result<ReleaseManifest> {
        let members = kr_release::verify_manifest(&self.signed.signed, document).map_err(
            |error| match error {
                kr_release::VerifyError::Document(error) => CliError::Other(shown!(
                    "the release's manifest is not a signed document: {}",
                    Shown::json(&error)
                )),
                kr_release::VerifyError::ReusedKey { .. }
                | kr_release::VerifyError::SharedKey { .. }
                | kr_release::VerifyError::UnsupportedKey { .. }
                | kr_release::VerifyError::Threshold => CliError::Other(Shown::said(
                    "the release's manifest is not signed by the release keys the update \
                         channel's root names",
                )),
                kr_release::VerifyError::DuplicateSignature => CliError::Other(Shown::said(
                    "the release's manifest lists the signature of one key twice",
                )),
                kr_release::VerifyError::MissingRole { .. } => CliError::Other(Shown::said(
                    "the update channel's root has no targets role, so it names no keys that sign \
                     a release's manifest",
                )),
                kr_release::VerifyError::NoCanonicalForm(_) => CliError::Other(Shown::said(
                    "the release's manifest holds a number that a signed document cannot hold: one \
                     written with a fraction or an exponent, a negative zero, or a whole number \
                     outside the 64-bit range",
                )),
            },
        )?;
        members.manifest().map_err(|_| {
            CliError::Other(Shown::said(
                "the release's manifest is not one this build reads, or lists files or stores a \
                 host cannot take",
            ))
        })
    }
}

/// Reads a manifest document without its signatures: what a first installation, which has no
/// root yet to check it against, takes a release's own word for.
///
/// # Errors
///
/// Returns a refusal when the document is not a release manifest.
pub fn read_manifest(document: &[u8]) -> Result<ReleaseManifest> {
    ReleaseManifest::read_document(document).map_err(|_| {
        CliError::Other(Shown::said(
            "the release's manifest is not one this build reads, or lists files or stores a host \
             cannot take",
        ))
    })
}

/// Reads a file of a release whole, refusing one longer than `limit`, a link and a pipe: it is
/// never followed and never waited for.
fn read_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    kr_ipc::install::read_regular_file(path, limit)
}

/// Checks that this host runs what a release is built for: its target, and an operating system at
/// or above its floor.
///
/// # Errors
///
/// Returns a refusal naming the target or the floor that does not hold.
pub fn check_system(manifest: &ReleaseManifest) -> Result<()> {
    if manifest.target != this_target() {
        return Err(CliError::Other(shown!(
            "the release is built for another system than this host's, which is {}",
            this_target()
        )));
    }
    let floor = manifest.os_floor;
    let needed = shown!("{}.{}", floor.version.major, floor.version.minor);
    match host_version(floor.system) {
        Some(version) if version >= floor.version => Ok(()),
        Some(version) => Err(CliError::Other(shown!(
            "the release needs {} {} or later, and this host has {}.{}",
            floor.system.as_str(),
            needed,
            version.major,
            version.minor
        ))),
        None => Err(CliError::Other(shown!(
            "the release needs {} {} or later, and which this host has could not be read",
            floor.system.as_str(),
            needed
        ))),
    }
}

/// How long the system's own tool that says its version is given.
#[cfg(unix)]
const TOOL_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How many bytes a tool may print: the tool that says a version prints a short line, and one that
/// prints more than this is given up on.
#[cfg(unix)]
const TOOL_OUTPUT: usize = 4096;

/// Runs `program` and returns what it printed, or nothing when it does not end and say it within
/// `within`, prints more than [`TOOL_OUTPUT`], or leaves a pipe that cannot be read, in which case
/// it is ended. Its output is read
/// without blocking, in the loop that waits for it to end, so that a descendant that keeps the pipe
/// open after the tool has exited holds the run for the bound and no longer, and one that writes
/// without end is given up on at once. The pipe is closed with the run.
#[cfg(unix)]
fn run_bounded(
    program: &str,
    arguments: &[&str],
    within: std::time::Duration,
) -> Option<std::process::Output> {
    use std::io::Read as _;

    let mut child = std::process::Command::new(program)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let ended = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let Some(mut pipe) = child.stdout.take() else {
        ended(&mut child);
        return None;
    };
    if rustix::fs::fcntl_setfl(&pipe, rustix::fs::OFlags::NONBLOCK).is_err() {
        ended(&mut child);
        return None;
    }
    let deadline = std::time::Instant::now() + within;
    let mut printed = Vec::new();
    let mut status = None;
    let mut open = true;
    loop {
        while open {
            if std::time::Instant::now() >= deadline {
                ended(&mut child);
                return None;
            }
            let mut buffer = [0_u8; 512];
            match pipe.read(&mut buffer) {
                Ok(0) => open = false,
                Ok(read) => {
                    printed.extend_from_slice(&buffer[..read]);
                    if printed.len() > TOOL_OUTPUT {
                        ended(&mut child);
                        return None;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                // A pipe that cannot be read says nothing of where the output ended.
                Err(_) => {
                    ended(&mut child);
                    return None;
                }
            }
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(finished)) => status = Some(finished),
                Ok(None) => {}
                Err(_) => {
                    ended(&mut child);
                    return None;
                }
            }
        }
        if let Some(status) = status
            && !open
        {
            return Some(std::process::Output {
                status,
                stdout: printed,
                stderr: Vec::new(),
            });
        }
        if std::time::Instant::now() >= deadline {
            ended(&mut child);
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// This host's version of what a floor is a version of, where it can be read: the system's own
/// record of its version, which no compatibility setting of a program changes.
#[cfg(windows)]
fn host_version(system: FloorSystem) -> Option<FloorVersion> {
    if system != FloorSystem::Windows {
        return None;
    }
    let (major, minor) = kr_ipc::install::windows_version().ok()?;
    Some(FloorVersion {
        major: u16::try_from(major).ok()?,
        minor: u16::try_from(minor).ok()?,
    })
}

/// This host's version of what a floor is a version of, where it can be read.
#[cfg(unix)]
fn host_version(system: FloorSystem) -> Option<FloorVersion> {
    let (program, arguments): (&str, &[&str]) = match system {
        FloorSystem::Macos if cfg!(target_os = "macos") => {
            ("/usr/bin/sw_vers", &["-productVersion"])
        }
        // `glibc 2.35`: the second word is the version.
        FloorSystem::Glibc if cfg!(target_os = "linux") => ("getconf", &["GNU_LIBC_VERSION"]),
        _ => return None,
    };
    let output = run_bounded(program, arguments, TOOL_WAIT)?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let version = text.split_whitespace().last()?;
    FloorVersion::leading(version)
}

/// What was written for a release: each file's path relative to the release, its length and its
/// digest, taken as it was written.
pub type Written = BTreeMap<String, (u64, Digest256)>;

/// What an archive may hold, in either form (`.tar.gz` on Unix, `.zip` on Windows): more than a
/// release is made of, and not so much that reading it exhausts the host. An archive is read before
/// any signature is checked, and on the pointer's path only a digest from an unsigned file vouches
/// for it, so a bound is applied to what an entry declares before the bytes it declares are read:
/// a `.tar.gz` entry that carries a long name or an extended header is refused by its declared size
/// before its data is read into memory.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most entries, directories among them. In a `.tar.gz` each long name, long link name and
    /// extended header counts as an entry too.
    pub entries: usize,
    /// The most bytes all the files hold together, as the entries say.
    pub total_bytes: u64,
    /// The most bytes one file holds, as its entry says.
    pub entry_bytes: u64,
    /// The most bytes the directory of entries takes, which a `.zip` reads whole before any entry
    /// is looked at. A `.tar.gz` has no such directory and does not read this.
    pub directory_bytes: u64,
    /// The longest an entry's name may be, in bytes. A `.tar.gz` entry that carries a long name or
    /// a long link name declares its size, and is refused when that is above this by more than the
    /// terminator and a closing slash, before its data is read.
    pub name_bytes: usize,
    /// The most parts an entry's name may have.
    pub depth: usize,
    /// The most bytes an extended header may hold, per file or for the whole archive. A `.tar.gz`
    /// entry that carries one declares its size, and is refused when that is above this, before its
    /// data is read. A `.zip` has no such header and does not read this.
    pub extension_bytes: usize,
}

impl Limits {
    /// A release holds a few hundred files and a few hundred megabytes: these are several times
    /// that.
    pub const DEFAULT: Self = Self {
        entries: 50_000,
        total_bytes: 8 * 1024 * 1024 * 1024,
        entry_bytes: 2 * 1024 * 1024 * 1024,
        directory_bytes: 64 * 1024 * 1024,
        name_bytes: 1024,
        depth: 32,
        extension_bytes: 64 * 1024,
    };
}

/// Opens an archive for reading without waiting for a writer: a pipe named as an archive would
/// otherwise hold the run for ever, under the update lock. A link is followed, since a person may
/// name an archive by one; what it leads to is checked to be a regular file.
#[cfg(unix)]
fn open_archive(path: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};

    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(std::io::Error::from)
}

/// Opens an archive for reading. What it is is checked on the open file before a byte is read: a
/// pipe is not a regular file.
#[cfg(windows)]
fn open_archive(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// Unpacks a release archive, `.zip` on Windows, into `staging`, an owner-only directory, and
/// returns the release's directory in it and what was written.
///
/// # Errors
///
/// Returns a refusal naming what is wrong with the archive, or the failure to read or write it.
#[cfg(windows)]
pub fn unpack(archive: &Path, staging: &Path) -> Result<(PathBuf, Written)> {
    let file = open_archive(archive).map_err(|error| {
        CliError::Other(shown!(
            "the archive {} could not be read: {}",
            Shown::root(archive),
            Shown::io(&error)
        ))
    })?;
    super::archive::unpack(file, archive, staging, &Limits::DEFAULT)
}

/// Unpacks a release archive, `.tar.gz`, into `staging`, an owner-only directory, and returns the
/// release's directory in it and what was written.
///
/// Every entry is under one top directory, which is the release's directory; an entry is a
/// directory or a file and nothing else. The first entry that is anything else, or whose path is
/// absolute, climbs out of the top directory or is not text, refuses the whole archive.
///
/// # Errors
///
/// Returns a refusal naming what is wrong with the archive, or the failure to read or write it.
#[cfg(unix)]
pub fn unpack(archive: &Path, staging: &Path) -> Result<(PathBuf, Written)> {
    unpack_within(archive, staging, &Limits::DEFAULT)
}

/// [`unpack`] with the bounds `limits` sets: the count of entries, the length and depth of a name,
/// the size of a file and the size of all of them are refused with the words the `.zip` reading
/// uses; the size that a long name or an extended header declares is refused before its data is
/// read. The entries are read as they come, so an archive that passes a bound has written what
/// came before it, which the caller removes with the staging directory; the manifest is never read.
///
/// # Errors
///
/// Returns a refusal naming what is wrong with the archive, or the failure to read or write it.
#[cfg(unix)]
pub fn unpack_within(
    archive: &Path,
    staging: &Path,
    limits: &Limits,
) -> Result<(PathBuf, Written)> {
    use std::os::unix::ffi::OsStrExt as _;

    let unreadable = |error: &std::io::Error| {
        CliError::Other(shown!(
            "the archive {} could not be read: {}",
            Shown::root(archive),
            Shown::io(error)
        ))
    };
    let file = open_archive(archive).map_err(|error| unreadable(&error))?;
    if !file
        .metadata()
        .map_err(|error| unreadable(&error))?
        .is_file()
    {
        return Err(refused_archive(archive, "is not a regular file"));
    }
    let mut entries =
        tar::Archive::new(flate2::read::GzDecoder::new(std::io::BufReader::new(file)));
    let mut top: Option<String> = None;
    let mut written = Written::new();
    let (mut counted, mut total) = (0_usize, 0_u64);
    // The folders that the unpack has made so far, below the staging directory.
    let mut folders = std::collections::BTreeSet::<PathBuf>::new();
    // What was read and describes the entry that comes next: a long name; whether a long link name
    // was read (it names what a link points at, which is refused, so only its standing there
    // counts); and an extended header, with the name it gives.
    let mut long_name: Option<Vec<u8>> = None;
    let mut long_link = false;
    let mut extended: Option<Option<Vec<u8>>> = None;
    // The entries are read raw. The tar crate otherwise reads a long name, a long link name or an
    // extended header whole into memory before it gives the entry that follows, whatever size the
    // header declares, so one such entry of a few megabytes of compressed zeros would fill memory
    // before any bound here was looked at. Here each of them is refused by its declared size, and
    // only then is its data read, so what is read is never more than a bound.
    for entry in entries
        .entries()
        .map_err(|error| unreadable(&error))?
        .raw(true)
    {
        let mut entry = entry.map_err(|error| unreadable(&error))?;
        counted += 1;
        if counted > limits.entries {
            return Err(refused_archive(
                archive,
                "holds more entries than a release does",
            ));
        }
        // The tar crate reads a size in the binary form from its low eight bytes alone, so a size
        // of 2^64 would read as nothing and its data as headers. No file of a release is near the
        // 8 GiB that needs the form.
        if entry.header().as_old().size[0] & 0x80 != 0 {
            return Err(refused_archive(
                archive,
                "has an entry that declares a size in a form that a release's archive does not use",
            ));
        }
        // A size field in the text form is read only as spaces, octal digits and then spaces or NUL
        // bytes, which is how a release's archive writes it. The tar crate's own reading of the
        // field is wider (a sign, a line feed, a byte after a NUL), and the size it gives is the
        // one that every bound below counts.
        if !plain_size_field(&entry.header().as_old().size) {
            return Err(refused_archive(
                archive,
                "has an entry whose size field is not plain octal digits, a form that a release's archive does not use",
            ));
        }
        let kind = entry.header().entry_type();
        let declared = entry.size();
        let name_body = kind.is_gnu_longname() || kind.is_gnu_longlink();
        let extension = kind.is_pax_local_extensions() || kind.is_pax_global_extensions();
        if name_body || extension {
            // A name's data is the name, a terminator and perhaps a closing slash.
            let bound = if name_body {
                limits.name_bytes.saturating_add(2)
            } else {
                limits.extension_bytes
            };
            if !usize::try_from(declared).is_ok_and(|declared| declared <= bound) {
                return Err(refused_archive(
                    archive,
                    if name_body {
                        "has an entry name longer than any a release has"
                    } else {
                        "has an extended header larger than any a release has"
                    },
                ));
            }
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut body)
                .map_err(|error| unreadable(&error))?;
            if !u64::try_from(body.len()).is_ok_and(|length| length == declared) {
                return Err(unreadable(&std::io::ErrorKind::UnexpectedEof.into()));
            }
            let twice = || refused_archive(archive, "has two headers describing the same entry");
            if kind.is_pax_global_extensions() {
                // A global header describes the archive, not a file, and names nothing: one that
                // gives a path is refused. Its other records are read and held to the refusals of an
                // entry's, and then none is used. It stands between no header and the entry that
                // the header describes.
                pax_path(archive, &body, true)?;
                if long_name.is_some() || long_link || extended.is_some() {
                    return Err(refused_archive(
                        archive,
                        "has a global extended header between a header and the entry it describes",
                    ));
                }
                continue;
            }
            if kind.is_gnu_longname() {
                if long_name.replace(body).is_some() {
                    return Err(twice());
                }
            } else if kind.is_gnu_longlink() {
                if std::mem::replace(&mut long_link, true) {
                    return Err(twice());
                }
            } else if extended.replace(pax_path(archive, &body, false)?).is_some() {
                return Err(twice());
            }
            continue;
        }
        let (long_name, extended_path) = (long_name.take(), extended.take().flatten());
        long_link = false;
        // A long name and an extended header's path for one entry name it twice.
        if long_name.is_some() && extended_path.is_some() {
            return Err(refused_archive(
                archive,
                "has an entry named by a long name and by an extended header, a form that a release's archive does not use",
            ));
        }
        // A sparse entry is a file written with its holes left out, which the tar crate's builder
        // does of a file that has some, on the systems that say so. It is refused, and said to
        // be, rather than read as the link or device it is not: a release archive has every file
        // whole.
        if kind.is_gnu_sparse() {
            return Err(refused_archive(archive, SPARSE_WORDS));
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err(refused_kind(archive, kind.as_byte()));
        }
        // The name as the tar format gives it: a long name first, then an extended header's, then
        // the header's own.
        let named = match (long_name, extended_path) {
            (Some(mut name), _) => {
                if name.last() == Some(&0) {
                    name.pop();
                }
                name
            }
            (None, Some(name)) => name,
            (None, None) => entry.path_bytes().into_owned(),
        };
        let path = Path::new(std::ffi::OsStr::from_bytes(&named));
        let raw = path.as_os_str().as_bytes();
        // A folder's name may end with a slash. A file's does not: the slash would be dropped below
        // and its data written as a file of the shorter name.
        if kind.is_file() && raw.ends_with(b"/") {
            return Err(refused_archive(
                archive,
                "has a file whose name ends with a slash, a form that a release's archive does not use",
            ));
        }
        let name = raw.strip_suffix(b"/").unwrap_or(raw);
        if name.len() > limits.name_bytes {
            return Err(refused_archive(
                archive,
                "has an entry name longer than any a release has",
            ));
        }
        if name.split(|byte| *byte == b'/').count() > limits.depth {
            return Err(refused_archive(
                archive,
                "has an entry nested deeper than any a release is",
            ));
        }
        // A folder has no data. The tar reader would otherwise inflate and drop whatever one declares
        // before it reads the next header, with no bound on the time that takes.
        if kind.is_dir() && entry.size() != 0 {
            return Err(refused_archive(archive, "has a folder that declares data"));
        }
        let size = entry.size();
        if size > limits.entry_bytes {
            return Err(refused_archive(
                archive,
                "has a file larger than any a release holds",
            ));
        }
        total = total.saturating_add(size);
        if total > limits.total_bytes {
            return Err(refused_archive(
                archive,
                "holds more bytes than a release does",
            ));
        }
        let (entry_top, relative) = split_entry(path).ok_or_else(|| {
            refused_archive(archive, "has an entry whose path is not a release's")
        })?;
        match &top {
            Some(top) if *top != entry_top => {
                return Err(refused_archive(
                    archive,
                    "has entries under more than one top directory",
                ));
            }
            Some(_) => {}
            None => top = Some(entry_top.clone()),
        }
        let directory = staging.join(&entry_top);
        let destination = relative
            .iter()
            .fold(directory.clone(), |path, part| path.join(part));
        // Every folder this makes counts as an entry against the bound and takes a block of the
        // disk: the folders that a path makes as well as the entry that names one, so that an
        // archive of folders and nothing else is bounded as one of files is.
        let made_for_the_path = fresh_folders(staging, destination.parent(), &mut folders);
        counted = counted.saturating_add(made_for_the_path);
        if counted > limits.entries {
            return Err(refused_archive(
                archive,
                "holds more entries than a release does",
            ));
        }
        if kind.is_dir() {
            let made = made_for_the_path + usize::from(folders.insert(destination.clone()));
            ensure_space(staging, folder_bytes(made.max(1)))?;
            create_directories(staging, &destination)?;
            continue;
        }
        if relative.is_empty() {
            return Err(refused_archive(
                archive,
                "has a file where its top directory goes",
            ));
        }
        if let Some(parent) = destination.parent() {
            create_directories(staging, parent)?;
        }
        ensure_space(
            staging,
            entry.size().saturating_add(folder_bytes(made_for_the_path)),
        )?;
        let summary = write_new(&destination, &mut entry)
            .map_err(|failure| write_failure(&destination, &failure))?;
        if written.insert(relative.join("/"), summary).is_some() {
            return Err(refused_archive(archive, "has the same file twice"));
        }
    }
    if long_name.is_some() || long_link || extended.is_some() {
        return Err(refused_archive(
            archive,
            "ends with a header that describes no entry",
        ));
    }
    let top = top.ok_or_else(|| refused_archive(archive, "is empty"))?;
    Ok((staging.join(top), written))
}

/// What a refusal of a sparse entry says.
#[cfg(unix)]
const SPARSE_WORDS: &str =
    "has a sparse entry, which a release's archive does not use: write every file whole";

/// The records of an extended header, read by their lengths: each is a decimal length with no
/// leading zero, a space, a key, `=`, a value and a line end, and the length counts the whole
/// record. Nothing is found where the body is not such records to its last byte: the tar crate's
/// own reader splits a body at line ends and drops what it cannot read, so a record after a blank
/// line in a value would not be seen by it.
#[cfg(unix)]
fn pax_records(body: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut records = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits == 0 || digits > 10 || rest[0] == b'0' || rest.get(digits) != Some(&b' ') {
            return None;
        }
        let length: usize = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
        // The length, a space, a key of one byte at least, `=` and the line end.
        if length < digits + 4 || length > rest.len() || rest[length - 1] != b'\n' {
            return None;
        }
        let inner = &rest[digits + 1..length - 1];
        let equals = inner.iter().position(|byte| *byte == b'=')?;
        if equals == 0 {
            return None;
        }
        records.push((&inner[..equals], &inner[equals + 1..]));
        rest = &rest[length..];
    }
    Some(records)
}

/// Whether the twelve bytes of a header's size field are spaces (none or more), octal digits (one
/// or more), and then spaces or NUL bytes to the field's end.
#[cfg(unix)]
fn plain_size_field(field: &[u8]) -> bool {
    let start = field.iter().take_while(|byte| **byte == b' ').count();
    let digits = field[start..]
        .iter()
        .take_while(|byte| matches!(**byte, b'0'..=b'7'))
        .count();
    digits > 0
        && field[start + digits..]
            .iter()
            .all(|byte| matches!(*byte, b' ' | 0))
}

/// Whether `key` is a key that a release's archive has: it does not begin with a space or a tab and
/// holds no NUL byte.
#[cfg(unix)]
fn plain_key(key: &[u8]) -> bool {
    !matches!(key.first(), Some(b' ' | b'\t')) && !key.contains(&0)
}

/// Reads the records of an extended header and refuses what a raw reading cannot honour: a body
/// that is not records, a key that is not plain, a `GNU.sparse.*` key (the POSIX form of a sparse
/// file, which is not expanded), a `size` key (it overrides the size the header gives, and a file
/// of the sizes a release holds never needs one), a key that gives a real size or holes data, and
/// a second `path`. Returns the `path` it gives, if any. A `global` header gives none: a path in
/// one is refused.
///
/// # Errors
///
/// Returns the refusal that names what is wrong with the header.
#[cfg(unix)]
fn pax_path(archive: &Path, body: &[u8], global: bool) -> Result<Option<Vec<u8>>> {
    let records = pax_records(body)
        .ok_or_else(|| refused_archive(archive, "has an extended header that cannot be read"))?;
    if !records.iter().all(|(key, _)| plain_key(key)) {
        return Err(refused_archive(
            archive,
            "has an extended header with a record key that begins with a blank or holds a NUL byte, a form that a release's archive does not use",
        ));
    }
    if records
        .iter()
        .any(|(key, _)| key.starts_with(b"GNU.sparse."))
    {
        return Err(refused_archive(archive, SPARSE_WORDS));
    }
    if records.iter().any(|(key, _)| *key == b"size") {
        return Err(refused_archive(
            archive,
            "has an extended header that sets a file's size, which a release's archive does not use",
        ));
    }
    if records
        .iter()
        .any(|(key, _)| REAL_SIZE_OR_HOLES_KEYS.contains(key))
    {
        return Err(refused_archive(
            archive,
            "has an extended header with a real size or holes data, a form that a release's archive does not use",
        ));
    }
    let mut paths = records.iter().filter(|(key, _)| *key == b"path");
    let path = paths.next().map(|(_, value)| value.to_vec());
    if paths.next().is_some() {
        return Err(refused_archive(
            archive,
            "has an extended header with two paths, a form that a release's archive does not use",
        ));
    }
    if global && path.is_some() {
        return Err(refused_archive(
            archive,
            "has a global extended header with a path, a form that a release's archive does not use",
        ));
    }
    Ok(path)
}

/// The keys of an extended header that give a file's real size or its holes.
#[cfg(unix)]
const REAL_SIZE_OR_HOLES_KEYS: [&[u8]; 2] = [b"SCHILY.realsize", b"SUN.holesdata"];

/// Packs the release unpacked at `tree` as the archive `kr host update --archive` takes, every entry
/// under the directory `top`, and writes it to `archive`.
///
/// A link in the tree is written as a link, which the archive's reading refuses by name; a file is
/// written whole. What the tree holds is checked by whoever unpacks the archive, against the
/// manifest it carries.
///
/// # Errors
///
/// Returns a refusal naming the failure to read the tree or write the archive.
#[cfg(unix)]
pub fn pack_tree(tree: &Path, top: &str, archive: &Path) -> Result<()> {
    let failed = |error: &std::io::Error| {
        CliError::Other(shown!(
            "the release at {} could not be packed to be offered as an update: {}",
            Shown::root(tree),
            Shown::io(error)
        ))
    };
    let file = std::fs::File::create(archive).map_err(|error| failed(&error))?;
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    // Every file whole, as a release archive has them: a file that has holes would otherwise be
    // written as a sparse entry, which an archive's reading refuses.
    builder.sparse(false);
    builder.follow_symlinks(false);
    builder
        .append_dir_all(top, tree)
        .map_err(|error| failed(&error))?;
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .and_then(|mut file| file.flush())
        .map_err(|error| failed(&error))
}

/// Copies an unpacked release's tree into `staging`, an owner-only directory, and returns the copy
/// and what was written.
///
/// A file is copied and a directory made; anything else in the tree, a link above all, refuses
/// the tree, since what it points at is not part of what the manifest describes.
///
/// # Errors
///
/// Returns a refusal naming what is wrong with the tree, or the failure to read or write it.
pub fn copy_tree(tree: &Path, staging: &Path) -> Result<(PathBuf, Written)> {
    let copy = staging.join("release");
    create_directories(staging, &copy)?;
    let mut written = Written::new();
    // What Windows would read as another name is refused here as it is in an archive, since a tree
    // reached through verbatim paths can hold names a copy could not keep as they are.
    #[cfg(windows)]
    let mut rules = kr_ipc::install::names::PathRules::new();
    let mut pending: Vec<(PathBuf, Vec<String>)> = vec![(tree.to_path_buf(), Vec::new())];
    while let Some((directory, relative)) = pending.pop() {
        let entries = std::fs::read_dir(&directory).map_err(|error| {
            CliError::Other(shown!(
                "the release at {} could not be read: {}",
                Shown::root(tree),
                Shown::io(&error)
            ))
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                CliError::Other(shown!(
                    "the release at {} could not be read: {}",
                    Shown::root(tree),
                    Shown::io(&error)
                ))
            })?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| refused_tree(tree, "holds a name that is not text"))?;
            let kind = entry.file_type().map_err(|error| {
                CliError::Other(shown!(
                    "the release at {} could not be read: {}",
                    Shown::root(tree),
                    Shown::io(&error)
                ))
            })?;
            let mut path = relative.clone();
            path.push(name);
            #[cfg(windows)]
            rules
                .admit(&path.join("/"), kind.is_dir())
                .map_err(|fault| refused_tree(tree, super::archive::reason_of(&fault)))?;
            let destination = path.iter().fold(copy.clone(), |at, part| at.join(part));
            if kind.is_dir() {
                create_directories(staging, &destination)?;
                pending.push((entry.path(), path));
            } else if kind.is_file() {
                let source = entry.path();
                let mut opened = std::fs::File::open(&source).map_err(|error| {
                    CliError::Other(shown!(
                        "the release at {} could not be read: {}",
                        Shown::root(tree),
                        Shown::io(&error)
                    ))
                })?;
                let length = opened.metadata().map(|about| about.len()).unwrap_or(0);
                ensure_space(staging, length)?;
                let summary = write_new(&destination, &mut opened)
                    .map_err(|failure| write_failure(&destination, &failure))?;
                written.insert(path.join("/"), summary);
            } else {
                return Err(refused_tree(
                    tree,
                    "holds something that is neither a file nor a directory, such as a link",
                ));
            }
        }
    }
    Ok((copy, written))
}

/// Splits an archive entry's path into its top directory and the parts below it, when it is a
/// relative path of text parts that stays inside that directory.
#[cfg(unix)]
fn split_entry(path: &Path) -> Option<(String, Vec<String>)> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            // `./release/...` is how some tools write a relative path.
            Component::CurDir if parts.is_empty() => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let top = parts.remove(0);
    Some((top, parts))
}

/// What a folder takes of the disk, for the check of the space that staging needs: one block.
#[cfg(unix)]
const FOLDER_BYTES: u64 = 4096;

/// What `count` folders take of the disk.
#[cfg(unix)]
fn folder_bytes(count: usize) -> u64 {
    FOLDER_BYTES.saturating_mul(u64::try_from(count).unwrap_or(u64::MAX))
}

/// How many of the folders from `directory` up to, and not including, `staging` are not in
/// `made` yet; they are put in it.
#[cfg(unix)]
fn fresh_folders(
    staging: &Path,
    directory: Option<&Path>,
    made: &mut std::collections::BTreeSet<PathBuf>,
) -> usize {
    directory
        .into_iter()
        .flat_map(Path::ancestors)
        .take_while(|folder| folder.starts_with(staging) && *folder != staging)
        .filter(|folder| made.insert(folder.to_path_buf()))
        .count()
}

/// Creates `directory` and its parents below `staging`, owner-only.
pub(super) fn create_directories(staging: &Path, directory: &Path) -> Result<()> {
    kr_ipc::paths::create_private_tree(staging, directory).map_err(|error| {
        CliError::Other(shown!(
            "the staging directory {} could not be made: {}",
            Shown::root(directory),
            Shown::ipc(&error)
        ))
    })
}

/// The step of writing a staged file that failed, so that a failure names what went wrong: the file
/// is created, its contents are read from where they come from, written, and flushed to disk.
#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    Create,
    Read,
    Write,
    Flush,
}

impl Step {
    const fn failed(self) -> &'static str {
        match self {
            Self::Create => "creating the file",
            Self::Read => "reading its contents from the release",
            Self::Write => "writing it",
            Self::Flush => "flushing it to disk",
        }
    }
}

/// A staged file that could not be written, and the step that failed.
pub(super) struct WriteFailure {
    step: Step,
    error: std::io::Error,
}

impl WriteFailure {
    fn at(step: Step) -> impl FnOnce(std::io::Error) -> Self {
        move |error| Self { step, error }
    }
}

/// Writes a new file from `source`, owner-only, and returns its length and digest.
///
/// # Errors
///
/// Returns the failure and the step it happened in: a failure of `source` is a failure to read, one
/// of the new file a failure to create, write or flush it.
pub(super) fn write_new(
    destination: &Path,
    source: &mut impl std::io::Read,
) -> std::result::Result<(u64, Digest256), WriteFailure> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Owner-only by mode here, and on Windows by the list the staging directory gives every file
    // made in it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.mode(kr_ipc::paths::OWNER_ONLY_FILE_MODE);
    }
    let mut file = options
        .open(destination)
        .map_err(WriteFailure::at(Step::Create))?;
    let mut hasher = sha2::Sha256::new();
    let mut length = 0_u64;
    let mut buffer = vec![0_u8; 256 * 1024];
    loop {
        let read = source
            .read(&mut buffer)
            .map_err(WriteFailure::at(Step::Read))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])
            .map_err(WriteFailure::at(Step::Write))?;
        length += read as u64;
    }
    file.sync_all().map_err(WriteFailure::at(Step::Flush))?;
    let digest: [u8; 32] = hasher.finalize().into();
    Ok((length, Digest256::from_bytes(digest)))
}

/// The free space a test says the disk has, so that a full disk is a condition of the test and not
/// of the machine it runs on. A debug build reads it from `KR_UPDATE_FREE_BYTES`.
#[cfg(debug_assertions)]
fn free_bytes_in_a_test() -> Option<u64> {
    std::env::var("KR_UPDATE_FREE_BYTES").ok()?.parse().ok()
}

/// A release build always reads the disk.
#[cfg(not(debug_assertions))]
const fn free_bytes_in_a_test() -> Option<u64> {
    None
}

/// Refuses to write `length` more bytes where that would leave less than [`SPACE_MARGIN`] free.
pub(super) fn ensure_space(directory: &Path, length: u64) -> Result<()> {
    #[cfg(unix)]
    let free = rustix::fs::statvfs(directory)
        .map(|about| about.f_bavail.saturating_mul(about.f_frsize))
        .map_err(std::io::Error::from);
    #[cfg(windows)]
    let free = kr_ipc::install::free_space(directory);
    let free = free.map_err(|error| {
        CliError::Other(shown!(
            "the free space at {} could not be read: {}",
            Shown::root(directory),
            Shown::io(&error)
        ))
    })?;
    let free = free_bytes_in_a_test().unwrap_or(free);
    if free < length.saturating_add(SPACE_MARGIN) {
        return Err(CliError::Other(shown!(
            "the filesystem of {} has {} bytes free, and staging the release needs {} more and \
             {} to spare",
            Shown::root(directory),
            free,
            length,
            SPACE_MARGIN
        )));
    }
    Ok(())
}

/// Checks what was written against the manifest: every file it lists, with its length and digest,
/// and nothing it does not list but the manifest itself.
///
/// # Errors
///
/// Returns a refusal counting the files that differ, are missing or are not listed.
pub fn check_files(manifest: &ReleaseManifest, written: &Written) -> Result<()> {
    let mut listed = std::collections::BTreeSet::new();
    let mut differing = 0_usize;
    let mut missing = 0_usize;
    for file in &manifest.files {
        listed.insert(file.path.as_str());
        match written.get(file.path.as_str()) {
            Some((length, digest)) if *length == file.length.get() && *digest == file.sha256 => {}
            Some(_) => differing += 1,
            None => missing += 1,
        }
    }
    let unlisted = written
        .keys()
        .filter(|path| path.as_str() != MANIFEST_FILE && !listed.contains(path.as_str()))
        .count();
    if differing + missing + unlisted > 0 {
        return Err(CliError::Other(shown!(
            "the release is not what its manifest says: {} of its files differ from it, {} it \
             lists are missing and {} are not listed",
            differing,
            missing,
            unlisted
        )));
    }
    Ok(())
}

/// Checks that the release lists every program a host of its target needs, as programs: a release
/// without one is refused whole, whatever else it holds and whoever signed it.
///
/// What is listed here is the release's own account of itself, and [`check_files`] has already held
/// the files to it. This holds the account to what a host runs: the command line, its restoration
/// guard, the control daemon, the worker, the description process, the forwarder, the plugin host
/// and the program that hands a web address to the owner's phone, each a program of `bin/`.
///
/// # Errors
///
/// Returns a refusal naming each program the manifest does not list.
pub fn check_programs(manifest: &ReleaseManifest) -> Result<()> {
    let missing = manifest.missing_programs();
    if missing.is_empty() {
        return Ok(());
    }
    Err(CliError::Other(shown!(
        "the release does not list every program of bin/ that a host needs: it lacks {}",
        Shown::joined(missing.into_iter().map(|name| shown!("`{}`", name)), ", ")
    )))
}

/// Reads the manifest a staged release holds, bounded.
///
/// # Errors
///
/// Returns a refusal when the release holds none, or one too large to be one.
pub fn manifest_document(release: &Path) -> Result<Vec<u8>> {
    let path = release.join(MANIFEST_FILE);
    read_bounded(&path, MAX_MANIFEST_LEN).map_err(|error| {
        CliError::Other(shown!(
            "the release has no manifest this host reads at {}: {}",
            Shown::root(&path),
            Shown::io(&error)
        ))
    })
}

/// Makes a staged release read-only, a program runnable as well, as its manifest says, and flushes
/// every file and directory of it.
///
/// The release's own directory is flushed and left writable: it is renamed into `versions/`
/// next, and a directory moves to another parent only while its own entries can be written, on
/// some systems. [`admit`] makes it read-only once it is there.
///
/// # Errors
///
/// Returns the failure to change or flush a file.
#[cfg(unix)]
pub fn seal(release: &Path, manifest: &ReleaseManifest) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let modes: BTreeMap<&str, FileMode> = manifest
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.mode))
        .collect();
    let mut directories = Vec::new();
    let mut pending: Vec<(PathBuf, Vec<String>)> = vec![(release.to_path_buf(), Vec::new())];
    while let Some((directory, relative)) = pending.pop() {
        directories.push(directory.clone());
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| sealing(&directory, Sealing::List, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| sealing(&directory, Sealing::List, &error))?;
            let mut path = relative.clone();
            path.push(entry.file_name().to_string_lossy().into_owned());
            let kind = entry
                .file_type()
                .map_err(|error| sealing(&entry.path(), Sealing::List, &error))?;
            if kind.is_dir() {
                pending.push((entry.path(), path));
                continue;
            }
            let mode = match modes.get(path.join("/").as_str()) {
                Some(FileMode::Executable) => 0o555,
                _ => 0o444,
            };
            let file = entry.path();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode))
                .map_err(|error| sealing(&file, Sealing::Permissions, &error))?;
            std::fs::File::open(&file)
                .map_err(|error| sealing(&file, Sealing::Open, &error))?
                .sync_all()
                .map_err(|error| sealing(&file, Sealing::Flush, &error))?;
        }
    }
    // Deepest first, so a directory is flushed after everything in it and made read-only last.
    for directory in directories.iter().rev() {
        std::fs::File::open(directory)
            .map_err(|error| sealing(directory, Sealing::Open, &error))?
            .sync_all()
            .map_err(|error| sealing(directory, Sealing::Flush, &error))?;
        if directory != release {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o555))
                .map_err(|error| sealing(directory, Sealing::Permissions, &error))?;
        }
    }
    Ok(())
}

/// Makes every file of the release at `release` read-only and unwritable by its owner, and every
/// directory under it unable to take a new name or lose one, then flushes each.
///
/// A file is flushed and then sealed by attribute and by a list that denies its owner every right
/// that writes it, since a flush asks for the right to write. A directory is flushed before it is
/// sealed, since a flush asks for the right to add a name, which sealing takes away; the release's own directory is flushed and left open: it is renamed into
/// `versions/` next, and [`admit`] seals it there. A program's mode is not a thing here: a file is
/// run when its name says it is a program.
///
/// # Errors
///
/// Returns the failure to change or flush a file.
#[cfg(windows)]
pub fn seal(release: &Path, _manifest: &ReleaseManifest) -> Result<()> {
    let mut directories = Vec::new();
    let mut pending: Vec<PathBuf> = vec![release.to_path_buf()];
    while let Some(directory) = pending.pop() {
        directories.push(directory.clone());
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| sealing(&directory, Sealing::List, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| sealing(&directory, Sealing::List, &error))?;
            let kind = entry
                .file_type()
                .map_err(|error| sealing(&entry.path(), Sealing::List, &error))?;
            if kind.is_dir() {
                pending.push(entry.path());
                continue;
            }
            let file = entry.path();
            // Flushed before it is sealed: a flush asks for the right to write, which sealing
            // takes away.
            std::fs::OpenOptions::new()
                .write(true)
                .open(&file)
                .map_err(|error| sealing(&file, Sealing::Open, &error))?
                .sync_all()
                .map_err(|error| sealing(&file, Sealing::Flush, &error))?;
            kr_ipc::install::seal_file(&file)
                .map_err(|error| sealing(&file, Sealing::Permissions, &error))?;
        }
    }
    // Deepest first, so a directory is flushed after everything in it and sealed last.
    for directory in directories.iter().rev() {
        kr_flush::flush_directory(directory, kr_flush::NameKind::Directory)
            .map_err(|error| sealing(directory, Sealing::Flush, &error))?;
        if directory != release {
            kr_ipc::install::seal_directory(directory)
                .map_err(|error| sealing(directory, Sealing::Permissions, &error))?;
        }
    }
    Ok(())
}

/// Moves a sealed release into the store's `versions/` in one rename, makes its directory
/// read-only, and flushes both directories the rename changed.
///
/// # Errors
///
/// Returns a refusal when a release of that name is already there, and the failure to move or
/// flush otherwise.
#[cfg(unix)]
pub fn admit(
    staged: &Path,
    store: &kr_ipc::install::Store,
    release: &kr_protocol::update::ReleaseName,
) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let destination = store.release_directory(release);
    if destination.exists() {
        return Err(CliError::Other(shown!(
            "the store already holds release {}",
            crate::shown::release(release)
        )));
    }
    std::fs::rename(staged, &destination)
        .map_err(|error| sealing(&destination, Sealing::Move, &error))?;
    std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o555))
        .map_err(|error| sealing(&destination, Sealing::Permissions, &error))?;
    let flushed = |directory: &Path| {
        std::fs::File::open(directory)
            .map_err(|error| sealing(directory, Sealing::Open, &error))?
            .sync_all()
            .map_err(|error| sealing(directory, Sealing::Flush, &error))
    };
    flushed(&store.versions())?;
    if let Some(parent) = staged.parent() {
        flushed(parent)?;
    }
    Ok(destination)
}

/// Moves a sealed release into the store's `versions/` in one rename, seals its directory, and
/// flushes both directories the rename changed.
///
/// # Errors
///
/// Returns a refusal when a release of that name is already there, and the failure to move or
/// flush otherwise.
#[cfg(windows)]
pub fn admit(
    staged: &Path,
    store: &kr_ipc::install::Store,
    release: &kr_protocol::update::ReleaseName,
) -> Result<PathBuf> {
    let destination = store.release_directory(release);
    if destination.exists() {
        return Err(CliError::Other(shown!(
            "the store already holds release {}",
            crate::shown::release(release)
        )));
    }
    std::fs::rename(staged, &destination)
        .map_err(|error| sealing(&destination, Sealing::Move, &error))?;
    kr_ipc::install::seal_directory(&destination)
        .map_err(|error| sealing(&destination, Sealing::Permissions, &error))?;
    let flushed = |directory: &Path| {
        kr_flush::flush_directory(directory, kr_flush::NameKind::Directory)
            .map_err(|error| sealing(directory, Sealing::Flush, &error))
    };
    flushed(&store.versions())?;
    if let Some(parent) = staged.parent() {
        flushed(parent)?;
    }
    Ok(destination)
}

/// The step of sealing a staged release that failed.
#[derive(Clone, Copy, Debug)]
enum Sealing {
    List,
    Open,
    Permissions,
    Flush,
    Move,
}

impl Sealing {
    const fn failed(self) -> &'static str {
        match self {
            Self::List => "listing it",
            Self::Open => "opening it",
            Self::Permissions => "making it read-only",
            Self::Flush => "flushing it to disk",
            Self::Move => "moving it into the store",
        }
    }
}

fn sealing(path: &Path, step: Sealing, error: &std::io::Error) -> CliError {
    CliError::Other(shown!(
        "the staged release could not be sealed at {}: {} failed: {}",
        Shown::root(path),
        step.failed(),
        Shown::io(error)
    ))
}

pub(super) fn refused_archive(archive: &Path, reason: &'static str) -> CliError {
    CliError::Other(shown!(
        "the archive {} is not a release this host installs: it {}",
        Shown::root(archive),
        reason
    ))
}

/// The characters tar's entry kinds are written with, from `!` to `~`.
#[cfg(unix)]
const GRAPHIC: &str = "!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

/// The refusal of an entry that is neither a file nor a directory, saying which kind it is by the
/// character tar gives it, with its usual name: `2` is a symbolic link, `1` a hard link.
#[cfg(unix)]
fn refused_kind(archive: &Path, kind: u8) -> CliError {
    let said = |kind: Shown| {
        shown!(
            "the archive {} is not a release this host installs: it has an entry of type {} that \
             is neither a file nor a directory, such as a link or a device",
            Shown::root(archive),
            kind
        )
    };
    CliError::Other(match kind {
        b'1' => said(Shown::said("1, a hard link")),
        b'2' => said(Shown::said("2, a symbolic link")),
        b'3' => said(Shown::said("3, a character device")),
        b'4' => said(Shown::said("4, a block device")),
        b'6' => said(Shown::said("6, a pipe")),
        // A kind with no usual name is shown as tar writes it: by its character where it has one.
        other if other.is_ascii_graphic() => {
            let at = usize::from(other - b'!');
            said(Shown::said(&GRAPHIC[at..=at]))
        }
        other => said(shown!("{}", other)),
    })
}

fn refused_tree(tree: &Path, reason: &'static str) -> CliError {
    CliError::Other(shown!(
        "the release at {} is not one this host installs: it {}",
        Shown::root(tree),
        reason
    ))
}

pub(super) fn write_failure(path: &Path, failure: &WriteFailure) -> CliError {
    CliError::Other(shown!(
        "the release could not be staged at {}: {} failed: {}",
        Shown::root(path),
        failure.step.failed(),
        Shown::io(&failure.error)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path inside one top directory is split into it and the parts below; anything that could
    /// leave it, or is not text, is not.
    #[cfg(unix)]
    #[test]
    fn an_archive_entry_stays_inside_its_top_directory() {
        assert_eq!(
            split_entry(Path::new("kalareach/bin/kr")),
            Some((
                "kalareach".to_owned(),
                vec!["bin".to_owned(), "kr".to_owned()]
            ))
        );
        assert_eq!(
            split_entry(Path::new("./kalareach/bin")),
            Some(("kalareach".to_owned(), vec!["bin".to_owned()]))
        );
        for refused in [
            "/kalareach/bin/kr",
            "kalareach/../escape",
            "../escape",
            "",
            ".",
        ] {
            assert_eq!(split_entry(Path::new(refused)), None, "{refused}");
        }
    }

    /// This build names a target a release can be built for.
    #[test]
    fn this_build_names_a_release_target() {
        assert_ne!(this_target(), "unsupported");
    }

    /// A tool that does not end is given a bound and ended, and one that ends is read.
    #[cfg(unix)]
    #[test]
    fn the_system_s_tool_is_given_a_bound_and_no_more() {
        let began = std::time::Instant::now();
        assert!(run_bounded("sleep", &["30"], std::time::Duration::from_millis(200)).is_none());
        assert!(
            began.elapsed() < std::time::Duration::from_secs(20),
            "the wait ended at its bound"
        );
        // A tool that ends while a descendant of it keeps its output open is not waited for past
        // the bound either: the pipe stays open until the descendant ends.
        let began = std::time::Instant::now();
        assert!(
            run_bounded(
                "sh",
                &["-c", "sleep 40 & echo hello"],
                std::time::Duration::from_millis(300)
            )
            .is_none()
        );
        assert!(
            began.elapsed() < std::time::Duration::from_secs(30),
            "the wait ended at its bound, not when the descendant did"
        );
        // The control: a tool that ends is read.
        let output = run_bounded("echo", &["hello"], std::time::Duration::from_secs(20))
            .expect("echo ends and says something");
        assert_eq!(output.stdout, b"hello\n");
    }

    /// A tool that writes without end is given up on at once, not read for as long as it writes:
    /// with a bound far beyond the watchdog, only the limit on what it may print ends the run.
    #[cfg(unix)]
    #[test]
    fn a_tool_that_never_stops_writing_is_given_up_on() {
        // On a thread of its own, so that a run that reads for ever fails the test and does not
        // hang it.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let output = run_bounded("yes", &[], std::time::Duration::from_secs(600));
            let _ = sender.send(output.is_none());
        });
        let given_up = receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the run of a tool that writes for ever ended");
        assert!(given_up, "what it wrote is not returned");
    }

    /// When the bound of a tool that a descendant keeps the output of ends, this run's end of the
    /// pipe is closed: nothing of it stays open, on a thread or otherwise, until the descendant
    /// ends. The descendant says what it finds when it writes: the pipe closed, or, as the control,
    /// open while the run still reads it. It says so in a file, which is waited for, and writes
    /// ten seconds after a bound of one, so that only a stall of nine seconds could reorder them.
    #[cfg(unix)]
    #[test]
    fn a_tool_s_pipe_is_closed_when_its_bound_ends() {
        let directory = tempfile::tempdir().expect("a directory");
        // The descendant writes after `seconds` and records whether the write went through; SIGPIPE
        // is ignored, so a closed pipe is an error to it and not its end. The write is a program's
        // own, so that a shell's buffer does not carry what it could not write into the file.
        let script = |seconds: u32| {
            format!(
                "(trap '' PIPE; sleep {seconds}; if /bin/echo late; then echo open > \"$1\"; else echo \
                 closed > \"$1\"; fi) & echo hello"
            )
        };
        let told = |flag: &std::path::Path| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !flag.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // What the descendant wrote is complete once it ends in a newline.
            while std::time::Instant::now() < deadline {
                let text = std::fs::read_to_string(flag).unwrap_or_default();
                if text.ends_with('\n') {
                    return text;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            String::new()
        };
        // The bound ends while the descendant holds the pipe, and its write finds it closed.
        let closed = directory.path().join("closed");
        assert!(
            run_bounded(
                "sh",
                &["-c", &script(10), "sh", &closed.display().to_string()],
                std::time::Duration::from_secs(1)
            )
            .is_none(),
            "the descendant holds the pipe past the bound"
        );
        assert_eq!(
            told(&closed),
            "closed\n",
            "the pipe was closed at the bound"
        );
        // The control: where the run waits for the descendant, its write goes through and is read.
        let open = directory.path().join("open");
        let output = run_bounded(
            "sh",
            &["-c", &script(1), "sh", &open.display().to_string()],
            std::time::Duration::from_secs(120),
        )
        .expect("the run ends when the descendant does");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("late"),
            "the write of a descendant is read while the run waits"
        );
        assert_eq!(told(&open), "open\n");
    }

    /// A release's manifest that is a pipe is refused at once, and one that is a link is not
    /// followed, where the update reads it.
    #[cfg(unix)]
    #[test]
    fn a_manifest_that_is_a_pipe_or_a_link_is_refused_at_once() {
        let directory = tempfile::tempdir().expect("a directory");
        let release = directory.path().join("release");
        std::fs::create_dir(&release).expect("a release");
        let began = std::time::Instant::now();
        let made = std::process::Command::new("mkfifo")
            .arg(release.join(MANIFEST_FILE))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "a pipe is made");
        assert!(manifest_document(&release).is_err());
        std::fs::remove_file(release.join(MANIFEST_FILE)).expect("the pipe goes");
        std::fs::write(directory.path().join("elsewhere.json"), b"{}").expect("a file elsewhere");
        std::os::unix::fs::symlink(
            directory.path().join("elsewhere.json"),
            release.join(MANIFEST_FILE),
        )
        .expect("a link");
        assert!(manifest_document(&release).is_err());
        assert!(
            began.elapsed() < std::time::Duration::from_secs(20),
            "neither was waited for"
        );
        // The control: a regular file is read.
        std::fs::remove_file(release.join(MANIFEST_FILE)).expect("the link goes");
        std::fs::write(release.join(MANIFEST_FILE), b"{}").expect("a manifest");
        assert_eq!(manifest_document(&release).expect("reads"), b"{}");
    }

    /// KR-REQ-26.09: the `.tar.gz` unpacker holds the bounds the `.zip` one holds, with the same
    /// words, and an archive that passes one is refused before its manifest is read: here, with
    /// no manifest in it at all, the refusal is the bound's and not a missing manifest's.
    #[cfg(unix)]
    #[test]
    fn a_tar_archive_past_a_bound_is_refused_with_the_words_of_the_bound() {
        let directory = tempfile::tempdir().expect("a directory");
        let pack = |entries: &[(&str, &[u8])]| {
            let file = directory.path().join("release.tar.gz");
            let encoder = flate2::write::GzEncoder::new(
                std::fs::File::create(&file).expect("an archive"),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(encoder);
            for (name, body) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                builder
                    .append_data(&mut header, name, *body)
                    .expect("an entry");
            }
            builder
                .into_inner()
                .expect("the end")
                .finish()
                .expect("done");
            file
        };
        // The unpacker writes into an owner-only directory and refuses one that is wider.
        let staged = |name: &str| {
            let staging = directory.path().join(name);
            let _ = std::fs::remove_dir_all(&staging);
            kr_ipc::paths::create_private_tree(&staging, &staging).expect("an owner-only staging");
            staging
        };
        let words = |archive: &Path, limits: &Limits| {
            let outcome = unpack_within(archive, &staged("staging"), limits);
            assert!(outcome.is_err(), "the archive is refused");
            outcome.err().map_or_else(String::new, |refused| {
                kr_client::shown::Said::said(&refused).to_string()
            })
        };
        let small = Limits {
            entries: 3,
            total_bytes: 10,
            entry_bytes: 6,
            name_bytes: 20,
            depth: 3,
            ..Limits::DEFAULT
        };

        let ok = pack(&[("r/a", b"12345"), ("r/b", b"12")]);
        let unpacked = unpack_within(&ok, &staged("ok"), &small);
        assert!(
            unpacked.is_ok(),
            "an archive inside every bound unpacks: {}",
            unpacked.err().map_or_else(String::new, |refused| {
                kr_client::shown::Said::said(&refused).to_string()
            })
        );

        let many = pack(&[("r/a", b""), ("r/b", b""), ("r/c", b""), ("r/d", b"")]);
        assert!(
            words(&many, &small).contains("holds more entries than a release does"),
            "the count of entries"
        );
        let long = pack(&[("r/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", b"")]);
        assert!(
            words(&long, &small).contains("has an entry name longer than any a release has"),
            "the length of a name"
        );
        let deep = pack(&[("r/a/b/c", b"")]);
        assert!(
            words(&deep, &small).contains("has an entry nested deeper than any a release is"),
            "the depth of a name"
        );
        let large = pack(&[("r/a", b"1234567")]);
        assert!(
            words(&large, &small).contains("has a file larger than any a release holds"),
            "the size of a file"
        );
        let heavy = pack(&[("r/a", b"123456"), ("r/b", b"12345")]);
        assert!(
            words(&heavy, &small).contains("holds more bytes than a release does"),
            "the size of all the files"
        );
    }

    /// KR-REQ-26.09: every folder that the unpack makes counts as an entry against the bound, the
    /// folders that a path makes as well as the ones that entries name, so an archive of nested empty
    /// folders is refused at the entries bound as one of files is.
    #[cfg(unix)]
    #[test]
    fn nested_empty_folders_are_refused_at_the_entries_bound() {
        let directory = tempfile::tempdir().expect("a directory");
        // The entries of a release archive that holds no data: a name that ends in a slash is a
        // folder, any other is an empty file.
        let pack = |names: &[&str]| {
            let file = directory.path().join("folders.tar.gz");
            let encoder = flate2::write::GzEncoder::new(
                std::fs::File::create(&file).expect("an archive"),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(encoder);
            for name in names {
                let mut header = tar::Header::new_gnu();
                header.set_path(name).expect("a name");
                header.set_entry_type(if name.ends_with('/') {
                    tar::EntryType::Directory
                } else {
                    tar::EntryType::Regular
                });
                header.set_size(0);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append(&header, std::io::empty()).expect("an entry");
            }
            builder
                .into_inner()
                .expect("the end")
                .finish()
                .expect("done");
            file
        };
        let staged = |name: &str| {
            let staging = directory.path().join(name);
            let _ = std::fs::remove_dir_all(&staging);
            kr_ipc::paths::create_private_tree(&staging, &staging).expect("an owner-only staging");
            staging
        };
        let limits = Limits {
            entries: 4,
            depth: 10,
            ..Limits::DEFAULT
        };
        let words = |names: &[&str], name: &str| {
            let outcome = unpack_within(&pack(names), &staged(name), &limits);
            assert!(outcome.is_err(), "{names:?} is refused");
            outcome.err().map_or_else(String::new, |refused| {
                kr_client::shown::Said::said(&refused).to_string()
            })
        };

        // The control: two folder entries make two folders, and they unpack.
        let staging = staged("control");
        let unpacked = unpack_within(&pack(&["r/", "r/a/"]), &staging, &limits);
        assert!(unpacked.is_ok(), "two folders unpack");
        assert!(
            staging.join("r").join("a").is_dir(),
            "the folders were made"
        );

        let refusal = "holds more entries than a release does";
        // One folder entry whose path makes five folders above it: six folders from one entry.
        assert!(
            words(&["r/a/b/c/d/e/"], "nested").contains(refusal),
            "the folders that a path makes"
        );
        // One file under the same path makes the same folders.
        assert!(
            words(&["r/a/b/c/d/file"], "deep-file").contains(refusal),
            "the folders a file's path makes"
        );
        // Three entries, each making new folders above it.
        assert!(
            words(&["r/a/", "r/b/c/", "r/d/e/f/"], "many").contains(refusal),
            "folders made one entry after another"
        );
    }

    /// One entry of a tar stream, made by hand: a header that declares `declared` bytes, and the
    /// `data` that follows it, which may be less.
    #[cfg(unix)]
    fn tar_entry(kind: tar::EntryType, name: &str, declared: u64, data: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_path(name).expect("a name");
        header.set_size(declared);
        header.set_mode(0o644);
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().next_multiple_of(512), 0);
        bytes
    }

    /// A gzip archive of `parts` and the two blocks that end a tar stream, in `directory`. A
    /// `damaged` one has a byte of the stream's CRC-32 changed, so that every read of the stream's
    /// end fails: a reader that takes data before it looks at the bound cannot say the bound's
    /// words.
    #[cfg(unix)]
    fn gzip_archive(directory: &Path, name: &str, parts: &[Vec<u8>], damaged: bool) -> PathBuf {
        use std::io::Write as _;

        let file = directory.join(name);
        let mut encoder = flate2::write::GzEncoder::new(
            std::fs::File::create(&file).expect("an archive"),
            flate2::Compression::fast(),
        );
        for part in parts {
            encoder.write_all(part).expect("a part");
        }
        encoder.write_all(&[0; 1024]).expect("the end");
        encoder.finish().expect("done");
        if damaged {
            let mut bytes = std::fs::read(&file).expect("the archive");
            let at = bytes.len() - 8;
            bytes[at] ^= 0xff;
            std::fs::write(&file, bytes).expect("the damaged archive");
        }
        file
    }

    /// An owner-only staging folder named `name` in `directory`, empty.
    #[cfg(unix)]
    fn staged_in(directory: &Path, name: &str) -> PathBuf {
        let staging = directory.join(name);
        let _ = std::fs::remove_dir_all(&staging);
        kr_ipc::paths::create_private_tree(&staging, &staging).expect("an owner-only staging");
        staging
    }

    /// The words of the refusal that unpacking `archive` ends with, nothing where it unpacks.
    #[cfg(unix)]
    fn refusal_of(archive: &Path, staging: &Path, limits: &Limits) -> String {
        unpack_within(archive, staging, limits)
            .err()
            .map_or_else(String::new, |refused| {
                kr_client::shown::Said::said(&refused).to_string()
            })
    }

    /// What unpacking an archive of `parts` gives: the archive is `<name>.tar.gz` in `directory` and
    /// its staging folder is `<name>`, so that no two of a case's archives share a path.
    #[cfg(unix)]
    fn unpacked_of(directory: &Path, name: &str, parts: &[Vec<u8>]) -> Result<(PathBuf, Written)> {
        let archive = gzip_archive(directory, &format!("{name}.tar.gz"), parts, false);
        unpack_within(&archive, &staged_in(directory, name), &Limits::DEFAULT)
    }

    /// The words of the refusal that unpacking an archive of `parts` ends with, as `unpacked_of`
    /// names it: nothing where it unpacks.
    #[cfg(unix)]
    fn said_of(directory: &Path, name: &str, parts: &[Vec<u8>]) -> String {
        unpacked_of(directory, name, parts)
            .err()
            .map_or_else(String::new, |refused| {
                kr_client::shown::Said::said(&refused).to_string()
            })
    }

    /// KR-REQ-26.09: a folder declares no data. One that declares some is refused as soon as its
    /// header is read, and its data is never inflated: the archive's end is damaged, so a reader
    /// that went on past the folder would fail with another refusal. A folder that declares none
    /// unpacks. A size of 8 GiB or more is written in the binary form, which is refused first.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_declares_data_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        // The data that follows the header is what a folder declares, up to sixteen bytes of it.
        let folder = |declared: u64| {
            let held = usize::try_from(declared.min(16)).expect("a size");
            tar_entry(EntryType::Directory, "r/", declared, &[b'a'; 16][..held])
        };
        let file = tar_entry(EntryType::Regular, "r/file", 3, b"abc");

        let plain = gzip_archive(
            directory.path(),
            "plain.tar.gz",
            &[folder(0), file.clone()],
            false,
        );
        let unpacked = unpack_within(
            &plain,
            &staged_in(directory.path(), "plain"),
            &Limits::DEFAULT,
        );
        assert!(unpacked.is_ok(), "a folder that declares no data unpacks");

        let folders_words = "has a folder that declares data";
        let binary_words = "declares a size in a form that a release's archive does not use";
        for (name, declared, words) in [
            ("byte", 1_u64, folders_words),
            ("megabyte", 1_u64 << 20, folders_words),
            ("gigabyte", 1_u64 << 30, folders_words),
            // A size of 8 GiB or more is written in the binary form, and that refusal comes first.
            ("terabyte", 1_u64 << 40, binary_words),
        ] {
            let archive = gzip_archive(
                directory.path(),
                "declares.tar.gz",
                &[folder(declared), file.clone()],
                true,
            );
            let said = refusal_of(
                &archive,
                &staged_in(directory.path(), name),
                &Limits::DEFAULT,
            );
            assert!(
                said.contains(words),
                "a folder that declares {declared} bytes: {said}"
            );
        }
    }

    /// One record of an extended header: its length, a space, the key, `=`, the value, a line end.
    #[cfg(unix)]
    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let rest = format!(" {key}={value}\n");
        let mut length = rest.len() + 1;
        while length.to_string().len() + rest.len() != length {
            length = length.to_string().len() + rest.len();
        }
        format!("{length}{rest}").into_bytes()
    }

    /// An extended header entry that holds `records`.
    #[cfg(unix)]
    fn pax_entry(records: &[u8]) -> Vec<u8> {
        tar_entry(
            tar::EntryType::XHeader,
            "././@PaxHeader",
            u64::try_from(records.len()).expect("a size"),
            records,
        )
    }

    /// A global extended header entry that holds `records`.
    #[cfg(unix)]
    fn pax_global_entry(records: &[u8]) -> Vec<u8> {
        tar_entry(
            tar::EntryType::XGlobalHeader,
            "pax_global_header",
            u64::try_from(records.len()).expect("a size"),
            records,
        )
    }

    /// `entry`, a header and its data, with the twelve bytes of the header's size field set to
    /// `field` and the header's checksum made again.
    #[cfg(unix)]
    fn with_size_field(mut entry: Vec<u8>, field: [u8; 12]) -> Vec<u8> {
        entry[124..136].copy_from_slice(&field);
        entry[148..156].fill(b' ');
        let sum: u32 = entry[..512].iter().map(|byte| u32::from(*byte)).sum();
        entry[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        entry
    }

    /// KR-REQ-26.09: a long name, a long link name, an extended header or a global one that declares
    /// more than its bound is refused by its declared size before its data is read, and each kind
    /// is reported by its own name. Each archive here holds a few bytes of data under a header
    /// that declares a gigabyte, and its stream is damaged at the end: a reader that took the data
    /// before it looked at the bound would fail the read, and not say the bound's words. At the
    /// exact bounds a long name of a folder and an extended header unpack, and one byte more is
    /// refused.
    #[cfg(unix)]
    #[test]
    fn a_long_name_or_an_extended_header_is_refused_by_its_declared_size() {
        use tar::EntryType;

        const GIGABYTE: u64 = 1 << 30;
        const NAME_WORDS: &str = "has an entry name longer than any a release has";
        const EXTENSION_WORDS: &str = "has an extended header larger than any a release has";
        let directory = tempfile::tempdir().expect("a directory");
        let entry = tar_entry;
        let record = pax_record;
        let pax = pax_entry;
        let archive_of =
            |name: &str, parts: &[Vec<u8>]| gzip_archive(directory.path(), name, parts, false);
        let damaged =
            |name: &str, parts: &[Vec<u8>]| gzip_archive(directory.path(), name, parts, true);
        let staged = |name: &str| staged_in(directory.path(), name);
        let refusal = |archive: &Path, name: &str, limits: &Limits| {
            refusal_of(archive, &staged(name), limits)
        };
        let small = Limits {
            name_bytes: 20,
            extension_bytes: 64,
            ..Limits::DEFAULT
        };
        let file = entry(EntryType::Regular, "r/other", 3, b"abc");

        // A long name that declares a gigabyte, and a long link name, an extended header and a
        // global one: refused by the bound, under the default limits and the small ones. Every
        // kind is tried, and the ones that failed are named together.
        let mut failed = Vec::new();
        for (kind, words) in [
            (EntryType::GNULongName, NAME_WORDS),
            (EntryType::GNULongLink, NAME_WORDS),
            (EntryType::XHeader, EXTENSION_WORDS),
            (EntryType::XGlobalHeader, EXTENSION_WORDS),
        ] {
            let archive = damaged(
                "declared.tar.gz",
                &[entry(kind, "././@LongLink", GIGABYTE, &[b'a'; 16])],
            );
            for limits in [&Limits::DEFAULT, &small] {
                let said = refusal(&archive, "declared", limits);
                if !said.contains(words) {
                    failed.push(format!("{kind:?}: {said}"));
                }
            }
        }
        assert!(
            failed.is_empty(),
            "a kind that declares a gigabyte was not refused by the bound: {failed:?}"
        );
        // The bound is on the declared size: more than the name, its terminator and a closing
        // slash is refused whatever the data is, and exactly that much is not.
        let over = damaged(
            "over.tar.gz",
            &[entry(
                EntryType::GNULongName,
                "././@LongLink",
                23,
                &[b'a'; 23],
            )],
        );
        assert!(refusal(&over, "over", &small).contains(NAME_WORDS));
        // The control: a folder's long name of the bound (twenty bytes), a slash and a NUL.
        let mut folder_name = b"r/".to_vec();
        folder_name.extend_from_slice(&[b'f'; 18]);
        folder_name.extend_from_slice(b"/\0");
        assert_eq!(folder_name.len(), small.name_bytes + 2);
        let folder = archive_of(
            "folder.tar.gz",
            &[
                entry(
                    EntryType::GNULongName,
                    "././@LongLink",
                    u64::try_from(folder_name.len()).expect("a size"),
                    &folder_name,
                ),
                entry(EntryType::Directory, "r/f", 0, &[]),
            ],
        );
        let unpacked = unpack_within(&folder, &staged("folder"), &small);
        assert!(
            unpacked.is_ok_and(|(_, written)| written.is_empty()),
            "a folder's long name of the bound unpacks"
        );
        // One byte more in the name is refused.
        let mut longer = folder_name.clone();
        longer.insert(2, b'f');
        let longer = damaged(
            "longer.tar.gz",
            &[entry(
                EntryType::GNULongName,
                "././@LongLink",
                u64::try_from(longer.len()).expect("a size"),
                &longer,
            )],
        );
        assert!(refusal(&longer, "longer", &small).contains(NAME_WORDS));
        // An extended header of exactly the bound unpacks, and one byte more is refused: a
        // `comment` record of the length that the bound names, in the default limits' name room.
        let exact = Limits {
            extension_bytes: 64,
            ..Limits::DEFAULT
        };
        let filler = |length: usize| {
            let mut value = String::new();
            loop {
                let made = record("comment", &value);
                if made.len() >= length {
                    assert_eq!(made.len(), length, "a record of that length");
                    return made;
                }
                value.push('c');
            }
        };
        let at_the_bound = archive_of(
            "at-the-bound.tar.gz",
            &[
                pax(&filler(64)),
                entry(EntryType::Regular, "r/x", 3, b"abc"),
            ],
        );
        assert!(
            unpack_within(&at_the_bound, &staged("at-the-bound"), &exact).is_ok(),
            "an extended header of exactly the bound unpacks"
        );
        let past_the_bound = damaged(
            "past-the-bound.tar.gz",
            &[
                pax(&filler(65)),
                entry(EntryType::Regular, "r/x", 3, b"abc"),
            ],
        );
        assert!(
            refusal(&past_the_bound, "past-the-bound", &exact).contains(EXTENSION_WORDS),
            "one byte more is refused"
        );

        // The controls: a long name of the longest length the limit allows, and an extended header
        // that gives a name, are read and name the entry that follows.
        let mut longest = b"r/".to_vec();
        longest.extend_from_slice(&[b'b'; 18]);
        longest.push(0);
        let named = archive_of(
            "named.tar.gz",
            &[
                entry(
                    EntryType::GNULongName,
                    "././@LongLink",
                    u64::try_from(longest.len()).expect("a size"),
                    &longest,
                ),
                file.clone(),
            ],
        );
        let (_, written) = unpack_within(&named, &staged("named"), &small).expect("a name inside");
        assert!(
            written.contains_key(&"b".repeat(18)),
            "the long name named the file: {:?}",
            written.keys().collect::<Vec<_>>()
        );
        let given = archive_of(
            "given.tar.gz",
            &[pax(&record("path", "r/pax-named")), file.clone()],
        );
        let (_, written) =
            unpack_within(&given, &staged("given"), &small).expect("a header inside its bound");
        assert!(
            written.contains_key("pax-named"),
            "the extended header named the file: {:?}",
            written.keys().collect::<Vec<_>>()
        );

        // A header that sets a file's size, or that holds a sparse file, is refused.
        let sized = archive_of("sized.tar.gz", &[pax(&record("size", "3")), file.clone()]);
        assert!(
            refusal(&sized, "sized", &small).contains("sets a file's size"),
            "a size in an extended header"
        );
        let sparse = archive_of(
            "sparse.tar.gz",
            &[pax(&record("GNU.sparse.major", "1")), file],
        );
        assert!(
            refusal(&sparse, "sparse", &small).contains("has a sparse entry"),
            "a sparse file by its extended header"
        );
    }

    /// KR-REQ-26.09: an entry whose size field is in the binary form is refused, whatever its kind
    /// and whatever number it holds: the tar reader takes only the low eight bytes of such a field,
    /// so a size of 2^64 would read as nothing and the data that follows as headers.
    #[cfg(unix)]
    #[test]
    fn a_size_in_the_binary_form_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let words = "declares a size in a form that a release's archive does not use";
        // The twelve bytes of a size field: the byte at index 11 holds 2^0, the one at 7 holds 2^32
        // and the one at 3 holds 2^64.
        let mut sixteen_gibibytes = [0_u8; 12];
        (sixteen_gibibytes[0], sixteen_gibibytes[7]) = (0x80, 4);
        let mut two_to_the_64 = [0_u8; 12];
        (two_to_the_64[0], two_to_the_64[3]) = (0x80, 1);
        let mut zero = [0_u8; 12];
        zero[0] = 0x80;
        let file = tar_entry(EntryType::Regular, "r/y", 3, b"abc");
        for (kind, name) in [
            (EntryType::Regular, "r/x"),
            (EntryType::Directory, "r/"),
            (EntryType::GNULongName, "././@LongLink"),
        ] {
            for (what, field) in [
                ("sixteen gibibytes", sixteen_gibibytes),
                ("two to the 64", two_to_the_64),
                ("zero", zero),
            ] {
                let entry = with_size_field(tar_entry(kind, name, 0, &[]), field);
                let archive = gzip_archive(
                    directory.path(),
                    "binary.tar.gz",
                    &[entry, file.clone()],
                    false,
                );
                let said = refusal_of(
                    &archive,
                    &staged_in(directory.path(), "binary"),
                    &Limits::DEFAULT,
                );
                assert!(said.contains(words), "{kind:?} with {what}: {said}");
            }
        }
    }

    /// KR-REQ-26.09: a size field is read only as spaces, octal digits and then spaces or NUL bytes,
    /// whatever the kind of the header, before its size is used for a bound, a read or a skip. The
    /// field as the tar crate's builder writes it and as an older packer writes it, with spaces
    /// before and after, unpacks. A bad field that the tar crate cannot read at all is refused as
    /// an archive that could not be read, and one that it does read, with a sign or a line feed
    /// among others, is refused with the form's own words; either way nothing is unpacked.
    #[cfg(unix)]
    #[test]
    fn a_size_field_that_is_not_plain_octal_digits_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let words = "has an entry whose size field is not plain octal digits";
        // The twelve bytes of a size field that begins with `text` and is NUL bytes after it.
        let padded = |text: &[u8]| {
            let mut field = [0_u8; 12];
            field[..text.len()].copy_from_slice(text);
            field
        };
        let file = tar_entry(EntryType::Regular, "r/y", 3, b"abc");
        let refused = [
            ("a plus sign", padded(b"+3")),
            ("a minus sign", padded(b"-3")),
            ("a line feed", padded(b"\n3")),
            ("a tab", padded(b"\t3")),
            ("a byte above 0x7f after a space", padded(b" \xc2\xa03")),
            ("a digit after a NUL", padded(b"3\x003")),
            ("a digit after a space", padded(b"3 3")),
            ("a letter after a digit", padded(b"3a")),
            ("an eight", padded(b"8")),
            ("a nine", padded(b"9")),
            ("spaces and no digit", [b' '; 12]),
            ("NUL bytes and no digit", [0; 12]),
        ];
        // The tar crate's own reader fails on a field that it cannot read at all, as the entry is
        // made and before the field's form is looked at: the archive is refused as one that could
        // not be read. Only a field that the crate does read reaches the words of the form's
        // refusal. The case asks the crate which of the two a field is.
        let read_by_the_crate = |field: &[u8; 12]| {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().size = *field;
            header.entry_size().is_ok()
        };
        let reads = refused
            .iter()
            .filter(|(_, field)| read_by_the_crate(field))
            .count();
        assert!(reads >= 4, "fields that the crate reads: {reads}");
        for (kind, name) in [
            (EntryType::Regular, "r/x"),
            (EntryType::Directory, "r/"),
            (EntryType::GNULongName, "././@LongLink"),
            (EntryType::GNULongLink, "././@LongLink"),
            (EntryType::XHeader, "././@PaxHeader"),
            (EntryType::XGlobalHeader, "pax_global_header"),
        ] {
            for (index, (what, field)) in refused.iter().enumerate() {
                let entry = with_size_field(tar_entry(kind, name, 3, b"abc"), *field);
                let archive = format!("refused-{kind:?}-{index}");
                let said = said_of(directory.path(), &archive, &[entry, file.clone()]);
                let expected = if read_by_the_crate(field) {
                    words
                } else {
                    "could not be read"
                };
                assert!(
                    !said.is_empty() && said.contains(expected),
                    "{kind:?} with {what}: {said}"
                );
                let staging = directory.path().join(&archive);
                assert_eq!(
                    std::fs::read_dir(&staging)
                        .expect("the staging folder")
                        .count(),
                    0,
                    "{kind:?} with {what}: the staging folder holds something of the archive"
                );
            }
        }

        // The controls: the field as the crate's builder writes it, and the plain forms around it.
        let controls = [
            ("the crate's own", None),
            ("one digit and NUL bytes", Some(padded(b"3"))),
            ("leading zeros and a NUL byte", Some(*b"00000000003\0")),
            ("leading zeros and a space", Some(*b"00000000003 ")),
            ("spaces before and one after", Some(*b"   00000003 ")),
            ("spaces on both sides", Some(padded(b"        3 "))),
        ];
        for (index, (what, field)) in controls.into_iter().enumerate() {
            let made = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
            let entry = match field {
                Some(field) => with_size_field(made, field),
                None => made,
            };
            let unpacked = unpacked_of(directory.path(), &format!("plain-{index}"), &[entry]);
            assert!(unpacked.is_ok(), "{what}: {:?}", unpacked.err());
        }
    }

    /// KR-REQ-26.09: a file whose name ends with a slash is refused, whichever of the three places
    /// gives the name: a long name, an extended header's `path` or the header's own. A folder's
    /// name may end with a slash, and a file whose name does not unpacks.
    #[cfg(unix)]
    #[test]
    fn a_file_whose_name_ends_with_a_slash_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let words = "has a file whose name ends with a slash";
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let long_name = |name: &[u8]| {
            tar_entry(
                EntryType::GNULongName,
                "././@LongLink",
                u64::try_from(name.len()).expect("a size"),
                name,
            )
        };

        let own = tar_entry(EntryType::Regular, "r/sub/", 3, b"abc");
        assert!(
            said_of(directory.path(), "own", &[own]).contains(words),
            "a file whose own name ends with a slash"
        );
        assert!(
            said_of(
                directory.path(),
                "long",
                &[long_name(b"r/sub/\0"), file.clone()]
            )
            .contains(words),
            "a file whose long name ends with a slash"
        );
        let extended = pax_entry(&pax_record("path", "r/sub/"));
        assert!(
            said_of(directory.path(), "extended", &[extended, file]).contains(words),
            "a file whose extended header's path ends with a slash"
        );

        // The controls: folders named with a slash by each of the three places, and a file whose
        // name has none.
        let folder = |name: &str| tar_entry(EntryType::Directory, name, 0, &[]);
        let (_, written) = unpacked_of(
            directory.path(),
            "folders",
            &[
                folder("r/"),
                folder("r/own/"),
                long_name(b"r/long/\0"),
                folder("shadowed"),
                pax_entry(&pax_record("path", "r/extended/")),
                folder("shadowed"),
                tar_entry(EntryType::Regular, "r/own/y", 3, b"abc"),
            ],
        )
        .expect("folders whose names end with a slash");
        assert!(written.contains_key("own/y"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: an extended header with two `path` records is refused, whatever the two say.
    /// One `path` among other records unpacks and names the file.
    #[cfg(unix)]
    #[test]
    fn a_second_path_record_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let words = "has an extended header with two paths";

        for (what, records) in [
            (
                "two different paths",
                [pax_record("path", "r/one"), pax_record("path", "r/two")].concat(),
            ),
            (
                "the same path twice",
                [pax_record("path", "r/one"), pax_record("path", "r/one")].concat(),
            ),
            (
                "a record between the two",
                [
                    pax_record("path", "r/one"),
                    pax_record("comment", "x"),
                    pax_record("path", "r/two"),
                ]
                .concat(),
            ),
        ] {
            assert!(
                said_of(
                    directory.path(),
                    "twice",
                    &[pax_entry(&records), file.clone()]
                )
                .contains(words),
                "{what}"
            );
        }

        let one = [
            pax_record("comment", "x"),
            pax_record("path", "r/one"),
            pax_record("mtime", "1700000000"),
        ]
        .concat();
        let (_, written) = unpacked_of(directory.path(), "once", &[pax_entry(&one), file])
            .expect("one path record");
        assert!(written.contains_key("one"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: a long name and an extended header's `path` for one entry are refused, in
    /// either order. An extended header that holds no `path` beside a long name names nothing and
    /// unpacks.
    #[cfg(unix)]
    #[test]
    fn a_long_name_and_a_path_for_one_entry_are_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let long_name = tar_entry(EntryType::GNULongName, "././@LongLink", 4, b"r/a\0");
        let with_path = pax_entry(&pax_record("path", "r/b"));
        let words = "has an entry named by a long name and by an extended header";

        assert!(
            said_of(
                directory.path(),
                "long-first",
                &[long_name.clone(), with_path.clone(), file.clone()]
            )
            .contains(words),
            "a long name, then an extended header with a path"
        );
        assert!(
            said_of(
                directory.path(),
                "path-first",
                &[with_path, long_name.clone(), file.clone()]
            )
            .contains(words),
            "an extended header with a path, then a long name"
        );

        // The control: an extended header that holds only a `comment` names nothing.
        let without_path = pax_entry(&pax_record("comment", "x"));
        let (_, written) = unpacked_of(
            directory.path(),
            "comment-only",
            &[long_name, without_path, file],
        )
        .expect("a long name beside an extended header with no path");
        assert!(written.contains_key("a"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: a global extended header that gives a `path` is refused. One that holds other
    /// records alone unpacks.
    #[cfg(unix)]
    #[test]
    fn a_global_header_with_a_path_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let words = "has a global extended header with a path";

        for (what, records) in [
            ("a path alone", pax_record("path", "r/g")),
            (
                "a path after other records",
                [pax_record("comment", "x"), pax_record("path", "r/g")].concat(),
            ),
        ] {
            assert!(
                said_of(
                    directory.path(),
                    "global-path",
                    &[pax_global_entry(&records), file.clone()]
                )
                .contains(words),
                "{what}"
            );
        }

        let others = [
            pax_record("comment", "x"),
            pax_record("mtime", "1700000000"),
        ]
        .concat();
        let (_, written) = unpacked_of(
            directory.path(),
            "global-others",
            &[pax_global_entry(&others), file],
        )
        .expect("a global header with no path");
        assert!(written.contains_key("x"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: the keys `SCHILY.realsize` and `SUN.holesdata` are refused in an extended
    /// header and in a global one, as `size` and the `GNU.sparse.` keys are. An extended header
    /// with a harmless key such as `mtime` unpacks.
    #[cfg(unix)]
    #[test]
    fn a_real_size_or_holes_data_key_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let words = "has an extended header with a real size or holes data";

        for (key, value) in [("SCHILY.realsize", "3"), ("SUN.holesdata", "0 3")] {
            let body = [pax_record("comment", "x"), pax_record(key, value)].concat();
            assert!(
                said_of(
                    directory.path(),
                    "local-key",
                    &[pax_entry(&body), file.clone()]
                )
                .contains(words),
                "{key} in an extended header"
            );
            assert!(
                said_of(
                    directory.path(),
                    "global-key",
                    &[pax_global_entry(&body), file.clone()]
                )
                .contains(words),
                "{key} in a global header"
            );
        }

        let harmless = pax_record("mtime", "1700000000");
        let (_, written) = unpacked_of(
            directory.path(),
            "local-harmless",
            &[pax_entry(&harmless), file.clone()],
        )
        .expect("an extended header with a harmless key");
        assert!(written.contains_key("x"), "{:?}", written.keys());
        assert!(
            unpacked_of(
                directory.path(),
                "global-harmless",
                &[pax_global_entry(&harmless), file]
            )
            .is_ok(),
            "a global header with a harmless key"
        );
    }

    /// KR-REQ-26.09: the records of an extended header, a local one or a global one, are read by
    /// their lengths. A blank line inside a value hides no record after it, so a `size` or a
    /// `GNU.sparse.` record is refused wherever it stands, and a body that is not records to its
    /// last byte is refused.
    #[cfg(unix)]
    #[test]
    fn an_extended_header_is_read_by_its_record_lengths() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let global = |records: &[u8]| {
            tar_entry(
                EntryType::XGlobalHeader,
                "pax_global_header",
                u64::try_from(records.len()).expect("a size"),
                records,
            )
        };
        let said = |name: &str, parts: &[Vec<u8>]| {
            let archive = gzip_archive(directory.path(), &format!("{name}.tar.gz"), parts, false);
            refusal_of(
                &archive,
                &staged_in(directory.path(), name),
                &Limits::DEFAULT,
            )
        };
        let sets_size = "has an extended header that sets a file's size";
        let sparse = "has a sparse entry";
        let unreadable = "has an extended header that cannot be read";

        // A blank line inside a value, then the record that sets a size: seen, and refused.
        let hidden = [pax_record("comment", "one\n\ntwo"), pax_record("size", "3")].concat();
        assert!(
            said("blank-local", &[pax_entry(&hidden), file.clone()]).contains(sets_size),
            "a size after a blank line in an extended header"
        );
        assert!(
            said("blank-global", &[global(&hidden), file.clone()]).contains(sets_size),
            "a size after a blank line in a global header"
        );
        let sparse_key = [
            pax_record("comment", "one\n\ntwo"),
            pax_record("GNU.sparse.major", "1"),
        ]
        .concat();
        assert!(
            said("sparse-local", &[pax_entry(&sparse_key), file.clone()]).contains(sparse),
            "a sparse key after a blank line in an extended header"
        );
        assert!(
            said("sparse-global", &[global(&sparse_key), file.clone()]).contains(sparse),
            "a sparse key in a global header"
        );
        // A global header that sets a size is refused although nothing of it is used.
        assert!(
            said(
                "size-global",
                &[global(&pax_record("size", "3")), file.clone()]
            )
            .contains(sets_size),
            "a size in a global header"
        );

        // A body that is not records to its last byte.
        for (what, body) in [
            ("no length", b"zz not records\n".to_vec()),
            ("a length past the body", b"99 a=b\n".to_vec()),
            ("a length with a leading zero", b"012 a=bcdef\n".to_vec()),
            ("a record with no line end", b"9 a=bcde ".to_vec()),
            ("no key", b"7 =abc\n".to_vec()),
            (
                "a byte other than a space after the length",
                b"7xa=bc\n".to_vec(),
            ),
            (
                "bytes after the records",
                [pax_record("comment", "x"), b"junk".to_vec()].concat(),
            ),
        ] {
            assert!(
                said("unreadable-local", &[pax_entry(&body), file.clone()]).contains(unreadable),
                "{what}, in an extended header"
            );
            assert!(
                said("unreadable-global", &[global(&body), file.clone()]).contains(unreadable),
                "{what}, in a global header"
            );
        }

        // The control: records that are well formed unpack and name the file.
        let named = [
            pax_record("comment", "one\n\ntwo"),
            pax_record("path", "r/pax-named"),
        ]
        .concat();
        let archive = gzip_archive(
            directory.path(),
            "named.tar.gz",
            &[pax_entry(&named), file],
            false,
        );
        let (_, written) = unpack_within(
            &archive,
            &staged_in(directory.path(), "named"),
            &Limits::DEFAULT,
        )
        .expect("records read by their lengths");
        assert!(written.contains_key("pax-named"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: a record's key that begins with a space or a tab, or holds a NUL byte, is
    /// refused in a local header and in a global one. A key with no blank at its start unpacks,
    /// whatever a blank or a NUL byte does inside the record's value.
    #[cfg(unix)]
    #[test]
    fn a_record_key_that_begins_with_a_blank_or_holds_a_nul_is_refused() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let words =
            "has an extended header with a record key that begins with a blank or holds a NUL";

        for (what, record) in [
            ("two spaces before a size", pax_record(" size", "99")),
            ("a tab before a size", pax_record("\tsize", "99")),
            ("a blank before a path", pax_record(" path", "r/other")),
            ("a NUL inside a key", pax_record("a\0b", "1")),
            ("a NUL before a size", pax_record("\0size", "99")),
        ] {
            let body = [pax_record("comment", "x"), record].concat();
            assert!(
                said_of(directory.path(), "local", &[pax_entry(&body), file.clone()])
                    .contains(words),
                "{what}, in an extended header"
            );
            assert!(
                said_of(
                    directory.path(),
                    "global",
                    &[pax_global_entry(&body), file.clone()]
                )
                .contains(words),
                "{what}, in a global header"
            );
        }

        // The control: a key with no blank at its start, and a blank or a NUL byte in a value or
        // inside a key's text after its first byte, unpack.
        let plain = [
            pax_record("comment", "x"),
            pax_record("a b", "1"),
            pax_record("note", "a\0b"),
            pax_record("path", "r/plain-named"),
        ]
        .concat();
        let (_, written) = unpacked_of(directory.path(), "plain", &[pax_entry(&plain), file])
            .expect("keys with no blank at their start");
        assert!(written.contains_key("plain-named"), "{:?}", written.keys());
    }

    /// KR-REQ-26.09: a long name, a long link name and an extended header each wait for the one
    /// entry they describe: a second of the kind, the archive's end and a global header while one
    /// waits are each refused.
    #[cfg(unix)]
    #[test]
    fn a_header_waits_for_its_entry_and_for_one_entry_only() {
        use tar::EntryType;

        let directory = tempfile::tempdir().expect("a directory");
        let first = tar_entry(EntryType::Regular, "r/first", 3, b"abc");
        let file = tar_entry(EntryType::Regular, "r/x", 3, b"abc");
        let long_name = tar_entry(EntryType::GNULongName, "././@LongLink", 4, b"r/a\0");
        let long_link = tar_entry(EntryType::GNULongLink, "././@LongLink", 4, b"r/b\0");
        let local = pax_entry(&pax_record("comment", "x"));
        let records = pax_record("comment", "y");
        let global = tar_entry(
            EntryType::XGlobalHeader,
            "pax_global_header",
            u64::try_from(records.len()).expect("a size"),
            &records,
        );
        let said = |name: &str, parts: &[Vec<u8>]| {
            let archive = gzip_archive(directory.path(), &format!("{name}.tar.gz"), parts, false);
            refusal_of(
                &archive,
                &staged_in(directory.path(), name),
                &Limits::DEFAULT,
            )
        };
        let twice = "has two headers describing the same entry";
        let at_the_end = "ends with a header that describes no entry";
        let between = "has a global extended header between a header and the entry it describes";

        for (what, header) in [
            ("a long name", &long_name),
            ("a long link name", &long_link),
            ("an extended header", &local),
        ] {
            assert!(
                said("twice", &[header.clone(), header.clone(), file.clone()]).contains(twice),
                "two of {what} for one entry"
            );
            assert!(
                said("end", &[first.clone(), header.clone()]).contains(at_the_end),
                "{what} at the archive's end"
            );
            assert!(
                said("between", &[header.clone(), global.clone(), file.clone()]).contains(between),
                "a global header after {what}"
            );
            // The control: the same header before its entry unpacks, and so does a global header
            // with nothing waiting.
            let archive = gzip_archive(
                directory.path(),
                "alone.tar.gz",
                &[global.clone(), header.clone(), file.clone()],
                false,
            );
            assert!(
                unpack_within(
                    &archive,
                    &staged_in(directory.path(), "alone"),
                    &Limits::DEFAULT
                )
                .is_ok(),
                "{what} before its entry"
            );
        }
    }
}
