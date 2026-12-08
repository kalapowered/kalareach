//! Changing files in a directory another program reads, and keeping what protects them.
//!
//! Two installers write into an application's own directory: the contact skill's
//! ([`crate::agent_tools`]) and the native bridge recipes the catalogue applies. What both need
//! lives here, once: a replacement that cannot leave a document truncated and keeps who can read
//! it, the refusal to replace a document whose access controls the replacement would not carry,
//! the durable directory entries, and the digests a change is recorded by.

use std::path::{Path, PathBuf};

use kr_flush::{NameKind, flush_directory};
use kr_protocol::scalars::Digest256;

use crate::error::{ControllerError, Result};

/// Creates a directory and makes the entry that names it durable.
pub(crate) fn create_directory_durably(path: &Path) -> Result<bool> {
    create_missing_durably(path, |directory| std::fs::create_dir(directory))
}

/// Creates a directory of this host's own and makes the entry that names it durable. What it makes
/// is owner-only on Unix whatever the process's mask; a directory that exists is used as it is, as
/// an earlier release may have made it with the mask's mode inside a state directory that was
/// always owner-only.
pub(crate) fn create_private_directory_durably(path: &Path) -> Result<()> {
    create_missing_durably(path, kr_ipc::paths::create_dir_all_owner_only).map(|_| ())
}

/// Makes each directory of `path` that is missing with `make`, and the entry of each durable.
fn create_missing_durably(
    path: &Path,
    make: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<bool> {
    let mut created = false;
    for directory in missing_ancestors(path) {
        match make(&directory) {
            Ok(()) => created = true,
            // Something else made it between the look and the call. It is not this host's to
            // claim, and claiming it would let a later removal delete somebody else's directory.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(storage(error)),
        }
        // The parent's own entry for it, not the new directory's contents: what has to survive is
        // the name, because everything written inside it is reached through that name.
        if let Some(parent) = directory.parent() {
            sync_directory(parent, NameKind::Directory)?;
        }
    }
    Ok(created)
}

/// Refuses to replace a document whose protection this host cannot carry across.
///
/// A replacement by rename gives the new file its own access control. The mode bits are carried
/// across; an access-control list is not, and reapplying one needs the platform's own calls. An
/// agent's configuration can hold a credential, and somebody who restricted it beyond the mode bits
/// meant it, so a document carrying one is refused before anything is written rather than quietly
/// weakened. So is one whose owner or group is not the one the replacement would get: on macOS and
/// Linux a document of root's, or of another group, in a directory this user may write would
/// become this user's. `instead` says what to do about a refusal, in the caller's own words.
pub(crate) fn guard_access_controls(path: &Path, instead: &str) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let extended = extended_access_controls(path).map_err(|error| match error {
        // A control this host does not evaluate is refused as one it cannot carry is, with the
        // same advice.
        ControllerError::PermissionDenied { detail } => ControllerError::PermissionDenied {
            detail: format!("{detail}; {instead}"),
        },
        other => other,
    })?;
    if extended {
        return Err(ControllerError::PermissionDenied {
            detail: format!("{} {NOT_CARRIED}; {instead}", display(path)),
        });
    }
    // Changing it means writing a new file beside it and renaming that over it. A directory that
    // grants access to whatever is created in it would give that grant to the replacement, and the
    // document being replaced does not have it. The write itself checks the copy it made; this
    // check is here so the refusal comes before anything is installed rather than half way through.
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if inheritable_access_controls(parent)? {
        return Err(ControllerError::PermissionDenied {
            detail: format!(
                "{} grants access to the files created in it, which {} does not have, and changing \
                 that document here would replace it with one that does; {instead}",
                display(parent),
                display(path)
            ),
        });
    }
    // The replacement belongs to this process's user and to the group the directory gives it, and
    // the rename hands both to the document. The write compares the copy it made; this is the same
    // comparison, made before anything is installed.
    #[cfg(unix)]
    if let Some(refusal) = owners_refusal(
        path,
        Owners::of(&std::fs::metadata(path).map_err(storage)?),
        Owners::of_new_file_in(parent)?,
    ) {
        return Err(ControllerError::PermissionDenied {
            detail: format!("{refusal}; {instead}"),
        });
    }
    Ok(())
}

/// Who a file belongs to.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Owners {
    user: u32,
    group: u32,
}

#[cfg(unix)]
impl Owners {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            user: metadata.uid(),
            group: metadata.gid(),
        }
    }

    /// Who a file this process creates in `directory` belongs to.
    ///
    /// The user this process acts as, and a group by the platform's rule: on Linux the group this
    /// process acts as, unless the directory passes its own on (its set-group-identifier bit), and
    /// elsewhere, macOS among them, the directory's.
    fn of_new_file_in(directory: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let directory = std::fs::metadata(directory).map_err(storage)?;
        let passes_its_group_on = directory.mode() & 0o2000 != 0;
        let group = if cfg!(target_os = "linux") && !passes_its_group_on {
            rustix::process::getegid().as_raw()
        } else {
            directory.gid()
        };
        Ok(Self {
            user: rustix::process::geteuid().as_raw(),
            group,
        })
    }
}

/// Why replacing `path`, which `document` owns, with a file `replacement` owns would change who can
/// read or change it, or nothing when it would not.
#[cfg(unix)]
fn owners_refusal(path: &Path, document: Owners, replacement: Owners) -> Option<String> {
    (document != replacement).then(|| {
        format!(
            "{} belongs to user {} and group {}, and a replacement written here would belong to \
             user {} and group {}, so replacing it would change who can read or change it",
            display(path),
            document.user,
            document.group,
            replacement.user,
            replacement.group
        )
    })
}

/// Returns true when the file carries access controls its mode bits do not describe.
///
/// # Errors
///
/// Returns [`ControllerError::Storage`] when the file's access controls cannot be read, because a
/// protection this host cannot read is one it cannot promise to keep.
#[cfg(target_os = "macos")]
pub(crate) fn extended_access_controls(path: &Path) -> Result<bool> {
    // A file with no list of its own has an empty one here: this platform keeps no mode bits in it,
    // so anything in it is an extra grant or an extra restriction somebody added.
    exacl::getfacl(path, None)
        .map(|entries| !entries.is_empty())
        .map_err(storage)
}

#[cfg(target_os = "linux")]
pub(crate) fn extended_access_controls(path: &Path) -> Result<bool> {
    // This platform keeps a POSIX access-control list in one extended attribute, and a file without
    // that attribute is described by its mode bits alone.
    let mut probe = [0_u8; 1];
    interpret_probe(rustix::fs::getxattr(
        path,
        "system.posix_acl_access",
        &mut probe[..],
    ))
}

/// Turns the answer to an access-control probe into what it says about the file.
#[cfg(target_os = "linux")]
fn interpret_probe(answer: std::result::Result<usize, rustix::io::Errno>) -> Result<bool> {
    match answer {
        // There is a list. One byte of it is as much as this needs to know, so a list longer than
        // the byte offered for it answers the question as well as a shorter one would.
        Ok(_) | Err(rustix::io::Errno::RANGE) => Ok(true),
        Err(rustix::io::Errno::NODATA) => Ok(false),
        // Anything else is a failure to look, including a filesystem that does not answer this
        // question: a refusal to answer is not an answer of "none". An NFSv4 share keeps its list
        // somewhere else entirely and refuses this one, and a file protected there must not be
        // replaced on the strength of a probe that never saw its protection.
        Err(error) => Err(storage(std::io::Error::from(error))),
    }
}

/// Returns true when the file has access controls a new file written beside it would not be
/// given: an owner other than the one this process gives the files it creates, a list protected
/// from its directory, absent or empty, or an entry set on the file itself where its list records
/// which entries it inherited.
///
/// A replacement is a new file renamed over the old one, and Windows gives a new file its owner
/// from this process and its lists from its directory. A list written the older way does not
/// record which entries it inherited, so an entry set on such a file is not seen here; the write
/// compares the copy it made with the file before either replaces the other, and refuses there.
///
/// # Errors
///
/// Returns [`ControllerError::Storage`] when the file's access cannot be read, and
/// [`ControllerError::PermissionDenied`] when it carries a control this host does not evaluate:
/// encryption, or an entry of a kind this host does not read.
#[cfg(windows)]
pub(crate) fn extended_access_controls(path: &Path) -> Result<bool> {
    let access =
        kr_ipc::paths::FileAccess::of(path).map_err(|refusal| refused_read(path, refusal))?;
    let owned = access
        .is_owned_as_new_files_are()
        .map_err(|refusal| refused_read(path, refusal))?;
    Ok(!owned || !access.records_nothing_set_here())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn extended_access_controls(path: &Path) -> Result<bool> {
    // Nothing here can read this platform's access controls, so nothing here can promise to keep
    // them. An existing document is refused rather than replaced.
    let _ = path;
    Ok(true)
}

/// Answers a refusal of the Windows access reader: a read that failed is a storage failure, and a
/// control the reader does not evaluate is a refusal to change the file.
#[cfg(windows)]
fn refused_read(path: &Path, refusal: kr_ipc::paths::AccessListRefusal) -> ControllerError {
    match refusal {
        kr_ipc::paths::AccessListRefusal::Unreadable(detail) => storage(std::io::Error::other(
            format!("{}: {detail}", display(path)),
        )),
        kr_ipc::paths::AccessListRefusal::Policy(detail) => ControllerError::PermissionDenied {
            detail: format!(
                "{}: {detail}, so this host cannot tell whether replacing it would change who can \
                 read it",
                display(path)
            ),
        },
    }
}

/// Returns true when files created in this directory are given access controls by it.
///
/// # Errors
///
/// Returns [`ControllerError::Storage`] when the directory's access controls cannot be read.
#[cfg(target_os = "macos")]
fn inheritable_access_controls(directory: &Path) -> Result<bool> {
    exacl::getfacl(directory, None)
        .map(|entries| {
            entries
                .iter()
                .any(|entry| entry.flags.contains(exacl::Flag::FILE_INHERIT))
        })
        .map_err(storage)
}

#[cfg(target_os = "linux")]
fn inheritable_access_controls(directory: &Path) -> Result<bool> {
    // What a directory gives the files made in it is its default list, in an attribute of its own.
    let mut probe = [0_u8; 1];
    interpret_probe(rustix::fs::getxattr(
        directory,
        "system.posix_acl_default",
        &mut probe[..],
    ))
}

/// On Windows a document whose descriptor records nothing set on it carries what its directory
/// gives its files, which a replacement made there is given too, so the directory is not read
/// here. Where the directory's list changed since the document inherited from it, or the document
/// was moved in from another directory, the write compares the copy it made with the document and
/// refuses there.
#[cfg(windows)]
fn inheritable_access_controls(directory: &Path) -> Result<bool> {
    let _ = directory;
    Ok(false)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn inheritable_access_controls(directory: &Path) -> Result<bool> {
    let _ = directory;
    Ok(true)
}

/// Why a document is refused when its access controls are ones a replacement would not carry.
#[cfg(not(windows))]
const NOT_CARRIED: &str =
    "is protected by an access-control list, and changing it here would not carry that across";

/// Why a document is refused when its access controls are ones a replacement would not carry.
#[cfg(windows)]
const NOT_CARRIED: &str = "has an owner or an access-control list that a new file in its directory \
     would not be given, and changing it here would change who can read it";

/// Why the copy about to take `document`'s place would change who can read it, or nothing when it
/// would not.
///
/// On macOS and Linux the copy was created with the document's mode bits, so what it can differ in
/// is an access-control list its directory gave it, and who it belongs to: this process's user, and
/// the group the directory gave it.
#[cfg(not(windows))]
fn copy_refusal(copy: &std::fs::File, temporary: &Path, document: &Path) -> Result<Option<String>> {
    let parent = document.parent().unwrap_or_else(|| Path::new("."));
    if extended_access_controls(temporary)? {
        return Ok(Some(format!(
            "a new file in {} is given an access-control list by the directory itself, so \
             replacing {} here would change who can read it",
            display(parent),
            display(document)
        )));
    }
    #[cfg(unix)]
    let refusal = owners_refusal(
        document,
        Owners::of(&std::fs::metadata(document).map_err(storage)?),
        Owners::of(&copy.metadata().map_err(storage)?),
    );
    #[cfg(not(unix))]
    let refusal = {
        let _ = copy;
        None
    };
    Ok(refusal)
}

/// Why the copy about to take `document`'s place would change who can read it, or nothing when it
/// would not.
///
/// On Windows the copy's owner and lists, read through the handle that created it, are compared
/// with the document's, read again now, whole.
#[cfg(windows)]
fn copy_refusal(copy: &std::fs::File, temporary: &Path, document: &Path) -> Result<Option<String>> {
    let parent = document.parent().unwrap_or_else(|| Path::new("."));
    let copy = kr_ipc::paths::FileAccess::read(copy)
        .map_err(|refusal| refused_read(temporary, refusal))?;
    let read = kr_ipc::paths::FileAccess::of(document)
        .map_err(|refusal| refused_read(document, refusal))?;
    Ok((copy != read).then(|| {
        format!(
            "a new file in {} is given another owner or access-control list than the file it \
             would replace, so replacing {} here would change who can read it",
            display(parent),
            display(document)
        )
    }))
}

/// Makes a directory's own entries durable.
///
/// A rename or an unlink is not on disk until the directory holding it is. `kind` is the name that
/// changed in it, a file's or a directory's, which is the right the flush's handle asks for on
/// Windows: a directory this host removed is flushed for a directory's name, the right it was
/// created under.
pub(crate) fn sync_directory(path: &Path, kind: NameKind) -> Result<()> {
    flush_directory(path, kind).map_err(storage)
}

/// Returns the directories that have to be created for this path to exist, outermost first.
pub(crate) fn missing_ancestors(path: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    let mut current = Some(path);
    while let Some(directory) = current {
        if directory.is_dir() {
            break;
        }
        missing.push(directory.to_path_buf());
        current = directory.parent();
    }
    missing.reverse();
    missing
}

pub(crate) fn read_digest(path: &Path) -> Result<Option<Digest256>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(digest_of(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(storage(error)),
    }
}

pub(crate) fn digest_of(bytes: &[u8]) -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(bytes))
}

/// The permissions a file another program only reads is created with: a skill's documentation, a
/// bridge's registration.
pub(crate) const READABLE: u32 = 0o644;

/// The permissions a configuration document or a host record is created with.
///
/// An application's configuration can hold a credential, so one this host creates is the owner's
/// alone.
pub(crate) const PRIVATE: u32 = 0o600;

/// Writes a file so a failure part way through cannot truncate what was there.
///
/// The replacement carries the permissions of what it replaces: a document somebody kept private
/// must not become world-readable because this host rewrote it under its own umask. A file that
/// did not exist is created with `default_mode`. On Windows the rename is tried again while
/// another program holds the document or the copy, as [`kr_flush::retry_while_held`] says, and
/// what the replacement stands on is compared again before every attempt.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8], default_mode: u32) -> Result<()> {
    write_atomically_unless(path, bytes, default_mode, &|| Ok(false)).map(|_| ())
}

/// [`write_atomically`], with one more look just before the rename: `superseded` is asked right
/// before each attempt at it, and where it answers true nothing is written, the copy is removed and
/// `false` is returned. A caller that edited a document it read uses it to see that the document is
/// still what it read. `true` is returned when the replacement was made.
pub(crate) fn write_atomically_unless(
    path: &Path,
    bytes: &[u8],
    default_mode: u32,
    superseded: &dyn Fn() -> Result<bool>,
) -> Result<bool> {
    write_atomically_reporting(path, bytes, default_mode, superseded).map_err(|failure| {
        match failure {
            WriteFailure::System(error) => storage(error),
            WriteFailure::Checked(error) | WriteFailure::Unsynced(error) => error,
        }
    })
}

/// Why a write did not finish.
pub(crate) enum WriteFailure {
    /// The file system refused or failed a step before the replacement, and this is its own error.
    System(std::io::Error),
    /// A check around the replacement refused, and the file was not replaced.
    Checked(ControllerError),
    /// The file was replaced, and the directory that holds it could not be made durable. The path
    /// holds the new bytes.
    Unsynced(ControllerError),
}

/// [`write_atomically_unless`], with the file system's own error where a step of the file system
/// failed. A caller that reads the kind of that error as a refusal of access uses this one.
pub(crate) fn write_atomically_reporting(
    path: &Path,
    bytes: &[u8],
    default_mode: u32,
    superseded: &dyn Fn() -> Result<bool>,
) -> std::result::Result<bool, WriteFailure> {
    use std::io::Write as _;

    let parent = path.parent().unwrap_or(Path::new("."));
    // A distinct name per write. A fixed one is a collision between two callers writing the same
    // file, and each would see the other's half-written bytes.
    let temporary = parent.join(format!(
        ".{}.{}.kalareach",
        file_name(path),
        hex(&kr_cbor::sha256(kr_ipc::new_uuid().as_bytes())[..6])
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

        // The permissions are set before the content exists. Writing first and narrowing after
        // would leave a readable copy of a private document for as long as the write takes, and
        // for good after a crash.
        let mode = std::fs::metadata(path)
            .ok()
            .map_or(default_mode, |existing| {
                existing.permissions().mode() & 0o777
            });
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = default_mode;
    // On Windows the copy's own handle reads its access back, which needs it to read as well.
    #[cfg(windows)]
    options.read(true);
    let mut file = options.open(&temporary).map_err(WriteFailure::System)?;
    // Why the copy may not take the document's place, if it may not. A directory can give what is
    // created in it access, an owner or a group its own files do not have, and the rename below
    // would hand that to the document being replaced. A check that cannot be made refuses as one
    // that fails does.
    let refusal =
        |copy: &std::fs::File| match path.exists().then(|| copy_refusal(copy, &temporary, path)) {
            None | Some(Ok(None)) => None,
            Some(Ok(Some(detail))) => Some(ControllerError::PermissionDenied { detail }),
            Some(Err(error)) => Some(error),
        };
    // Checked before anything is written into the copy, and again before every attempt at the
    // rename below. Neither refusal leaves the copy behind.
    let written = match refusal(&file) {
        Some(refused) => Err(WriteFailure::Checked(refused)),
        // The bytes reach the disk before the rename that publishes them, and the directory entry
        // reaches it before this call returns, so a record written before an effect is on disk
        // before the effect begins.
        None => file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(WriteFailure::System)
            .and_then(|()| {
                // On Windows another program can hold the document or the copy for a moment, and
                // the rename is tried again while it does. The document can be replaced, or given
                // other access, while the rename waits, so the comparison is made again before
                // every attempt, through the copy's own handle, which the rename leaves open. The
                // caller's last look at the document comes with it, so that a document saved
                // since the caller read it is not put back to what the caller read.
                let mut stopped = None;
                let mut vetoed = false;
                let renamed = kr_flush::retry_while_held(|| {
                    if let Some(error) = refusal(&file) {
                        stopped = Some(error);
                        return Ok(());
                    }
                    match superseded() {
                        Ok(false) => std::fs::rename(&temporary, path),
                        Ok(true) => {
                            vetoed = true;
                            Ok(())
                        }
                        Err(error) => {
                            stopped = Some(error);
                            Ok(())
                        }
                    }
                });
                match stopped {
                    Some(error) => Err(WriteFailure::Checked(error)),
                    None => renamed.map(|()| !vetoed).map_err(WriteFailure::System),
                }
            }),
    };
    drop(file);
    let replaced = match written {
        Ok(replaced) => replaced,
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
    };
    if !replaced {
        let _ = std::fs::remove_file(&temporary);
        return Ok(false);
    }
    // The rename is not on disk until the directory holding it is. A failure here is reported
    // rather than swallowed: a record that claims durability it does not have is worse than one
    // that says it could not be written.
    sync_directory(parent, NameKind::File)
        .map(|()| true)
        .map_err(WriteFailure::Unsynced)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned())
}

pub(crate) fn display(path: &Path) -> String {
    path.display().to_string()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
        text
    })
}

pub(crate) fn storage(error: std::io::Error) -> ControllerError {
    ControllerError::Storage {
        operation: "change an agent's configuration",
        detail: error.to_string(),
    }
}

/// Returns this user's home directory.
pub(crate) fn home_directory() -> Option<PathBuf> {
    home_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

/// Returns the home directory `home` names, and else the one `profile` names: a value that is empty
/// or is not an absolute path names none.
fn home_from(
    home: Option<std::ffi::OsString>,
    profile: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    kr_ipc::paths::absolute_path(home).or_else(|| kr_ipc::paths::absolute_path(profile))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(unix)]
    use kr_ipc::testing::second_group::another_group_where_possible;

    /// Opens `file` with a handle that shares reading and writing but not its deletion, as a
    /// program that reads each file as it is written holds it.
    #[cfg(windows)]
    pub(crate) fn hold(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;

        /// Reading and writing are shared; deleting is not.
        const FILE_SHARE_READ_WRITE: u32 = 0x0001 | 0x0002;

        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(file)
            .expect("the file is held")
    }

    /// Counts the renames refused as held on this thread while the guard stands. At the first of
    /// them, `meanwhile` is given the hold, and lets go of it when it drops it.
    #[cfg(windows)]
    pub(crate) fn at_the_first_refusal(
        holding: std::fs::File,
        meanwhile: impl FnOnce(std::fs::File) + 'static,
    ) -> (
        std::rc::Rc<std::cell::Cell<u32>>,
        kr_flush::testing::AfterHeldRefusal,
    ) {
        let refusals = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&refusals);
        let mut first = Some((holding, meanwhile));
        let hook = kr_flush::testing::after_held_refusal(move || {
            counted.set(counted.get() + 1);
            if let Some((holding, meanwhile)) = first.take() {
                meanwhile(holding);
            }
        });
        (refusals, hook)
    }

    /// The names a directory holds.
    #[cfg(windows)]
    fn names_in(directory: &Path) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(directory)
            .expect("lists the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect()
    }

    /// A home directory that is empty or is not an absolute path is not set: the user profile is
    /// then asked, and where it names none either there is no home directory.
    #[test]
    fn a_home_that_is_empty_or_relative_is_not_set() {
        let given = std::ffi::OsString::from(if cfg!(windows) {
            r"C:\kr-given"
        } else {
            "/kr-given"
        });
        let profile = std::ffi::OsString::from(if cfg!(windows) {
            r"C:\kr-profile"
        } else {
            "/kr-profile"
        });
        let no_directory = [
            None,
            Some(""),
            Some("kalareach-test"),
            Some("./x"),
            Some(".."),
        ]
        .map(|value| value.map(std::ffi::OsString::from));
        for value in no_directory {
            assert_eq!(home_from(value.clone(), None), None, "{value:?}");
            assert_eq!(home_from(None, value.clone()), None, "{value:?}");
            assert_eq!(
                home_from(value.clone(), Some(profile.clone())),
                Some(PathBuf::from(&profile)),
                "{value:?}"
            );
            assert_eq!(
                home_from(Some(given.clone()), value.clone()),
                Some(PathBuf::from(&given)),
                "{value:?}"
            );
        }
        assert_eq!(
            home_from(Some(given.clone()), Some(profile)),
            Some(PathBuf::from(given))
        );
    }

    /// On Windows a document that another program holds without sharing its deletion, as a
    /// scanner holds a file it has just seen written, is replaced once that program lets go, and
    /// nothing is left beside it.
    #[cfg(windows)]
    #[test]
    fn a_held_document_is_replaced_once_it_is_let_go() {
        let directory = tempfile::tempdir().expect("a directory");
        let document = directory.path().join("settings.json");
        write_atomically(&document, b"first", PRIVATE).expect("creates it");
        let (refusals, guard) = at_the_first_refusal(hold(&document), drop);
        let replaced = write_atomically(&document, b"second", PRIVATE);
        drop(guard);
        replaced.expect("replaced once it is let go");
        assert_eq!(refusals.get(), 1, "refused once while it was held");
        assert_eq!(std::fs::read(&document).expect("reads it"), b"second");
        assert_eq!(names_in(directory.path()), ["settings.json"]);
    }

    /// On Windows the comparison a replacement stands on is made again before every attempt at
    /// its rename: a document given an entry of its own while its held replacement waits is not
    /// replaced. It keeps its bytes and the access it was given, and nothing is left beside it.
    #[cfg(windows)]
    #[test]
    fn a_document_given_another_access_while_its_replacement_waits_is_not_replaced() {
        let directory = tempfile::tempdir().expect("a directory");
        let document = directory.path().join("settings.json");
        write_atomically(&document, b"first", PRIVATE).expect("creates it");
        let granted = document.clone();
        let (refusals, guard) = at_the_first_refusal(hold(&document), move |holding| {
            // Somebody grants everyone reading while the first attempt is refused.
            let output = std::process::Command::new("icacls.exe")
                .arg(&granted)
                .args(["/grant", "*S-1-1-0:(R)"])
                .output()
                .expect("icacls starts");
            assert!(output.status.success(), "icacls: {output:?}");
            drop(holding);
        });
        let written = write_atomically(&document, b"second", PRIVATE);
        drop(guard);
        let refused = written.expect_err("refused once the document's access changed");
        assert_eq!(refusals.get(), 1);
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains("another owner or access-control list")),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(&document).expect("reads it"), b"first");
        let access = kr_ipc::paths::FileAccess::of(&document).expect("reads its access");
        let copy = directory.path().join("copy.json");
        std::fs::write(&copy, b"x").expect("a file made beside it");
        assert_ne!(
            access,
            kr_ipc::paths::FileAccess::of(&copy).expect("reads its access"),
            "the document keeps the entry it was given"
        );
        std::fs::remove_file(&copy).expect("removes the file made beside it");
        assert_eq!(names_in(directory.path()), ["settings.json"]);
    }

    /// On Linux a document that carries a POSIX access-control list is refused, and so is one in a
    /// directory whose default list a replacement would be given. A document with neither is let
    /// through. The probe behind both offers one byte of the list and takes "longer than the byte"
    /// as "there is one".
    #[cfg(target_os = "linux")]
    #[test]
    fn a_document_with_a_posix_list_is_told_apart_from_one_without() {
        // The attribute's own layout: a version, then one eight-byte row per entry, each a tag, the
        // rights it allows and the user or group it names. Naming a user is what makes the list
        // say more than the mode bits do, and the user named is this process's own, which every
        // user namespace maps.
        let named = rustix::process::getuid().as_raw();
        let mut list = 2_u32.to_le_bytes().to_vec();
        for (tag, rights, who) in [
            (0x0001_u16, 0x0006_u16, u32::MAX),
            (0x0002, 0x0004, named),
            (0x0004, 0x0004, u32::MAX),
            (0x0010, 0x0004, u32::MAX),
            (0x0020, 0x0004, u32::MAX),
        ] {
            list.extend_from_slice(&tag.to_le_bytes());
            list.extend_from_slice(&rights.to_le_bytes());
            list.extend_from_slice(&who.to_le_bytes());
        }
        let give = |path: &Path, attribute: &str| {
            rustix::fs::setxattr(path, attribute, &list, rustix::fs::XattrFlags::empty())
                .unwrap_or_else(|error| {
                    panic!(
                        "this host would not put a list on {}: {error}",
                        path.display()
                    )
                });
        };
        let directory = tempfile::tempdir().expect("a directory");
        let document = directory.path().join("settings.json");
        std::fs::write(&document, b"{}").expect("writes the document");
        let guarded = directory.path().join("guarded");
        std::fs::create_dir(&guarded).expect("a directory beside it");
        let inside = guarded.join("settings.json");
        std::fs::write(&inside, b"{}").expect("writes the document inside it");

        guard_access_controls(&document, "edit it by hand")
            .expect("a document with its mode bits alone is let through");
        guard_access_controls(&inside, "edit it by hand")
            .expect("so is one in a directory that gives its files nothing");

        give(&document, "system.posix_acl_access");
        let refused = guard_access_controls(&document, "edit it by hand")
            .expect_err("a document with a list is refused");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { .. }),
            "{refused:?}"
        );

        give(&guarded, "system.posix_acl_default");
        let refused = guard_access_controls(&inside, "edit it by hand")
            .expect_err("a document in a directory with a default list is refused");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { .. }),
            "{refused:?}"
        );
    }

    /// A document is replaced whole and nothing is left beside it. Where this host reads access
    /// controls, a copy made in the document's own directory keeps who can read it, so the check
    /// at the replacement lets it take the document's place; anywhere else every replacement is
    /// refused, and the document keeps its bytes.
    #[test]
    fn a_document_is_replaced_whole_and_nothing_is_left_beside_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let document = directory.path().join("settings.json");
        write_atomically(&document, b"first", PRIVATE).expect("creates it");
        let replaced = write_atomically(&document, b"second", PRIVATE);
        // A compile-time value rather than a conditional test, so both answers are checked on
        // every platform this crate builds for.
        if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
            replaced.expect("replaces it");
            assert_eq!(std::fs::read(&document).expect("reads it"), b"second");
        } else {
            let refused = replaced.expect_err("refuses to replace it");
            assert!(
                matches!(refused, ControllerError::PermissionDenied { .. }),
                "{refused:?}"
            );
            assert_eq!(std::fs::read(&document).expect("reads it"), b"first");
        }
        let names: Vec<_> = std::fs::read_dir(directory.path())
            .expect("lists the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, ["settings.json"], "no copy is left beside it");
    }

    /// A folder that does not let this account add a file gives the inner write the system's own
    /// error, with its kind, so that a caller can read it as a refusal of access; the public write
    /// says the same refusal as a storage failure, and the document keeps its bytes.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_refuses_a_new_file_gives_the_systems_own_error_from_the_inner_write() {
        use std::os::unix::fs::PermissionsExt as _;

        /// Gives the folder its access back when a case ends, even by a failed assertion.
        struct FolderAccess(PathBuf);

        impl Drop for FolderAccess {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let directory = tempfile::tempdir().expect("a directory");
        let document = directory.path().join("settings.json");
        write_atomically(&document, b"first", PRIVATE).expect("creates it");
        let _access = FolderAccess(directory.path().to_path_buf());
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o555))
            .expect("takes the right to add a file");
        if std::fs::File::create(directory.path().join("probe")).is_ok() {
            // The superuser may add a file to any folder, so there is nothing to show for it.
            return;
        }
        let reported = write_atomically_reporting(&document, b"second", PRIVATE, &|| Ok(false));
        assert!(
            matches!(&reported, Err(WriteFailure::System(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied),
            "the system's own error, of the kind 'permission denied'"
        );
        let public = write_atomically_unless(&document, b"second", PRIVATE, &|| Ok(false));
        assert!(
            matches!(public, Err(ControllerError::Storage { .. })),
            "{:?}",
            public.as_ref().err()
        );
        assert_eq!(std::fs::read(&document).expect("reads it"), b"first");
    }

    /// KR-REQ-11.50: on macOS and Linux a document whose group is not the one a replacement written
    /// beside it would get is not replaced: the copy that would take its place is refused, and so
    /// is the document, before anything is written. The document keeps its bytes and its group. A
    /// host that gives no second group stands the case down, with the line that says why; a run
    /// that sets `KR_REQUIRE_SECOND_GROUP` fails it instead.
    #[cfg(unix)]
    #[test]
    fn a_document_of_another_group_is_not_replaced() {
        use std::os::unix::fs::MetadataExt as _;

        let directory = tempfile::tempdir().expect("a directory");
        let Some(group) = another_group_where_possible(directory.path()) else {
            return;
        };
        let document = directory.path().join("settings.json");
        std::fs::write(&document, b"first").expect("writes");
        std::os::unix::fs::chown(&document, None, Some(group))
            .expect("the document is given another group of this user's");
        let group_of = |path: &Path| std::fs::metadata(path).expect("reads").gid();
        match write_atomically(&document, b"second", PRIVATE) {
            Ok(()) => panic!(
                "replaced, and its group is now {} rather than {group}",
                group_of(&document)
            ),
            Err(refused) => assert!(
                matches!(refused, ControllerError::PermissionDenied { ref detail }
                    if detail.contains(&format!("group {group}"))),
                "{refused:?}"
            ),
        }
        assert_eq!(std::fs::read(&document).expect("reads it"), b"first");
        assert_eq!(group_of(&document), group);
        let names: Vec<_> = std::fs::read_dir(directory.path())
            .expect("lists the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, ["settings.json"], "no copy is left beside it");
        let refused = guard_access_controls(&document, "do it by hand")
            .expect_err("refused before anything is written");
        assert!(
            matches!(refused, ControllerError::PermissionDenied { ref detail }
                if detail.contains(&format!("group {group}")) && detail.ends_with("do it by hand")),
            "{refused:?}"
        );
    }

    /// KR-REQ-11.50: the decision the guard and the copy check make on macOS and Linux, with the
    /// owners given, since a test cannot make another user's file: a document of another user, or
    /// of another group, is refused, naming the document and both owners, and the person's own is
    /// not. Where this user belongs to one group only, this is the group case too.
    #[cfg(unix)]
    #[test]
    fn a_document_another_user_or_group_owns_is_refused_naming_both() {
        let path = Path::new("/home/someone/.claude.json");
        let own = Owners {
            user: 501,
            group: 20,
        };
        for (document, named) in [
            (Owners { user: 0, group: 20 }, "user 0 and group 20"),
            (
                Owners {
                    user: 501,
                    group: 80,
                },
                "user 501 and group 80",
            ),
        ] {
            let refusal = owners_refusal(path, document, own).expect("refused");
            assert!(
                refusal.contains("/home/someone/.claude.json")
                    && refusal.contains(named)
                    && refusal.contains("would belong to user 501 and group 20"),
                "{refusal}"
            );
        }
        assert_eq!(owners_refusal(path, own, own), None, "the person's own");
    }

    /// The owners a replacement is taken to get are the ones a file made in its directory gets:
    /// in a directory that passes its group on to what is made in it, and in one that does not.
    /// The part that needs a second group stands down where the host gives none, with the line that
    /// says why; a run that sets `KR_REQUIRE_SECOND_GROUP` fails it instead.
    #[cfg(unix)]
    #[test]
    fn a_new_file_gets_the_owners_the_guard_expects() {
        use std::os::unix::fs::PermissionsExt as _;

        let made = |directory: &Path| {
            let probe = directory.join("probe");
            std::fs::write(&probe, b"").expect("a probe");
            let owners = Owners::of(&std::fs::metadata(&probe).expect("the probe"));
            std::fs::remove_file(&probe).expect("the probe goes");
            owners
        };
        let directory = tempfile::tempdir().expect("a directory");
        assert_eq!(
            Owners::of_new_file_in(directory.path()).expect("reads"),
            made(directory.path())
        );
        let Some(group) = another_group_where_possible(directory.path()) else {
            return;
        };
        let passing = directory.path().join("passing");
        std::fs::create_dir(&passing).expect("a directory");
        std::os::unix::fs::chown(&passing, None, Some(group))
            .expect("another group of this user's");
        std::fs::set_permissions(&passing, std::fs::Permissions::from_mode(0o2700))
            .expect("the directory passes its group on");
        assert_eq!(
            Owners::of_new_file_in(&passing).expect("reads"),
            made(&passing)
        );
        assert_eq!(made(&passing).group, group);
    }

    /// The Linux probe's answers, including the one that is not an answer.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_that_cannot_answer_is_not_read_as_no_list() {
        assert!(interpret_probe(Ok(1)).expect("a list"));
        assert!(interpret_probe(Err(rustix::io::Errno::RANGE)).expect("a longer list"));
        assert!(!interpret_probe(Err(rustix::io::Errno::NODATA)).expect("no list"));
        // An NFSv4 share keeps its list somewhere this probe cannot see and refuses the question.
        // A refusal to answer is not an answer of "none".
        assert!(interpret_probe(Err(rustix::io::Errno::NOTSUP)).is_err());
    }

    /// A read of a file's access that failed is a storage failure, and a control the reader does
    /// not evaluate is a refusal to change the file.
    #[cfg(windows)]
    #[test]
    fn a_refused_read_of_a_files_access_is_answered_by_its_kind() {
        use kr_ipc::paths::AccessListRefusal;

        let path = Path::new("C:\\somewhere\\config.toml");
        assert!(matches!(
            refused_read(
                path,
                AccessListRefusal::Unreadable("it could not be read".to_owned())
            ),
            ControllerError::Storage { .. }
        ));
        assert!(matches!(
            refused_read(
                path,
                AccessListRefusal::Policy("it is encrypted".to_owned())
            ),
            ControllerError::PermissionDenied { .. }
        ));
    }
}
