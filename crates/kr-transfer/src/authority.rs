//! Handle-based filesystem authority.
//!
//! Section 14 paragraph 5 says filesystem authority resolves to environment-local **opened**
//! directory and object handles, not to validated path strings. That is what this module is: an
//! [`AuthorisedDirectory`] owns an open directory descriptor, and every descendant is opened
//! relative to it, one component at a time, with symbolic links and reparse points refused rather
//! than followed. The final object's identity and its permitted use are revalidated through the
//! handle before anything reads or writes it.
//!
//! ## The no-escape policy, qualified
//!
//! * A name is relative, in this crate's own accepted form: no root, no drive prefix, no `..`, no
//!   `.`, no empty component, no NUL or other control byte, no separator other than `/`, none of
//!   the characters Windows refuses in a filename, no trailing dot or space on a component, no
//!   alternate-data-stream colon, and no Windows reserved device name with or without an
//!   extension. The same rules apply on every platform, so a name that one host accepts is a name
//!   every host accepts.
//! * A name is resolved **one component at a time, and the descent produces the object**. Each
//!   component is opened with the no-follow open against the handle above it, checked as it is
//!   opened, and then *kept open* as the directory the next component is opened in. The last
//!   component is opened in the last directory the descent checked. Nothing resolves the whole
//!   name again afterwards, because a second resolution is a second chance to land somewhere
//!   else: what a check said about a directory is true of the directory the open then happened
//!   in, which is the same object the handle holds.
//! * A component that is a symbolic link or a reparse point at the moment it is resolved fails the
//!   lookup instead of redirecting it, and so does the object itself. What a held handle costs is
//!   stated below with the other residuals.
//! * An authority can be **confined to one mount**, and one that is refuses every name that
//!   resolves through, or ends on, a directory or file somewhere else. A link is not the only way
//!   a path reaches content the path does not name: a directory mounted over a name inside the
//!   tree reaches another tree entirely, and the path that gets there crosses nothing. A bind
//!   mount shares its device with what it came from, so the device number alone does not see one,
//!   and the mount the **handle** was resolved through is what is compared: the prefix opens, the
//!   subdirectory that comes back, and the file a read returns, which is the handle the bytes come
//!   from. A caller asks for that rule when what it reads has to be the tree it named and nothing
//!   grafted into it; an authority that has not asked for it resolves as it always did.
//! * **A tree is removed the way a name is resolved.** [`AuthorisedDirectory::remove_tree`] goes
//!   through the handle the caller checked and through handles it opens itself, one directory at
//!   a time and on the mount it started on. It follows nothing, takes a directory's name only
//!   while that name still holds the directory it emptied, answers Ok only once each directory
//!   it emptied is gone (on Windows, once its name is gone: the platform cannot remove a
//!   directory whose handle is open, so nothing is left to ask), and a removal that stops says
//!   where and keeps what it removed rather than pretending otherwise. What it leaves to whoever
//!   may write in a directory is stated with the method.
//! * Each step is one directory-relative open: `openat2` with `RESOLVE_BENEATH` on Linux,
//!   `openat` with `O_NOFOLLOW` on the other Unix systems, a relative `NtCreateFile` on Windows.
//!   [`cap_std`] owns those three implementations, which is why this module is the policy and not
//!   the syscalls. Every platform takes the same descent. On Windows this crate adds its own check
//!   for
//!   `FILE_ATTRIBUTE_REPARSE_POINT`, because `cap_std`'s no-follow test recognises name-surrogate
//!   reparse tags (junctions and symbolic links) and not every reparse point.
//! * After the open, the object's stable filesystem identity (device and inode, or volume serial
//!   and file index) is read back **through the handle** and checked against the policy the caller
//!   asked for. A directory handle's own identity is recorded when it is opened, so a scope
//!   reopened after a restart is refused unless it finds the same object.
//! * An environment identity travels with every handle. A handle from one environment is never
//!   accepted by another, which is how a Windows path and a WSL path stay separate rather than
//!   aliasing. An operation across two handles, such as a rename, refuses two different
//!   environments before it resolves either name.
//!
//! ## What this does not do
//!
//! Three residuals, stated rather than implied.
//!
//! * It removes path-resolution races. It does not make an authorised file private: another
//!   process running as the same operating-system user can open and write a file this host has
//!   authorised, and nothing here prevents that. Where immutability matters, as it does for a
//!   download, the host stages its own copy instead of trusting an open handle.
//! * A directory moved out of the authorised tree *while* a name is being resolved through it is
//!   still descended into, and so is everything under it: the handle is what the descent holds,
//!   and a handle keeps its object wherever the name goes. Nothing re-establishes that such a
//!   directory is still beneath the root. That is the same rule the rest of this module is built
//!   on — the grant follows the object, not the name — and it is the price of the leaf being the
//!   thing the descent checked rather than whatever the name reaches next.
//! * A regular file with a **second hard link** is an alias this module does not decide. A
//!   confined authority compares the mount of every directory it descends through and of the file
//!   a read returns, so a directory or a file mounted into the tree is refused; a second name in
//!   another directory of the same filesystem is a name, not a mount, and nothing about the path
//!   says it is there.

use std::ffi::{OsStr, OsString};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use cap_fs_ext::{DirExt as _, FollowSymlinks, MetadataExt as _, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, File, OpenOptions};
use kr_flush::{NameKind, flush_held_directory};
use kr_protocol::ids::EnvironmentId;
use kr_protocol::project::FilesystemIdentity;
use kr_protocol::scalars::U64;

use crate::filesystem::{FilesystemId, RecordedIdentity, Settled, filesystem_of, settle};

/// Longest accepted relative name, in bytes.
pub const MAX_RELATIVE_NAME_LEN: usize = 4096;

/// Longest accepted component of a relative name, in bytes.
pub const MAX_COMPONENT_LEN: usize = 255;

/// How many directories deep a recursive removal goes before it refuses.
///
/// Every directory on the way down stays open until everything in it is gone, so this is also the
/// most directory handles one removal holds at once.
pub const MAX_REMOVAL_DEPTH: usize = 128;

/// Windows device names, which name a device rather than a file whatever directory they appear in.
const RESERVED_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Characters Windows refuses in a filename.
///
/// A name this crate accepts has to be a name every platform accepts, so these are refused
/// everywhere even though Unix would take them. The colon is refused earlier, for the whole name,
/// because it also introduces a drive and an alternate data stream.
const FORBIDDEN_CHARACTERS: &[char] = &['<', '>', '"', '|', '?', '*'];

/// Why a name or an object was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Escape {
    /// The name is empty.
    #[error("a relative name cannot be empty")]
    Empty,
    /// The name is absolute, or names a root or a drive.
    #[error("{name} is not relative to the authorised directory")]
    NotRelative {
        /// The name that was given.
        name: String,
    },
    /// The name contains a traversal segment.
    #[error("a relative name cannot contain a parent segment")]
    ParentSegment,
    /// The name contains a current-directory segment.
    #[error("a relative name cannot contain a current-directory segment")]
    CurrentSegment,
    /// The name contains an empty component.
    #[error("a relative name cannot contain an empty component")]
    EmptyComponent,
    /// The name contains a byte that cannot appear in a filename.
    #[error("{detail}")]
    ForbiddenByte {
        /// Which byte, and where.
        detail: String,
    },
    /// A component names a device rather than a file.
    #[error("{component} names a device rather than a file")]
    ReservedName {
        /// The component.
        component: String,
    },
    /// The name or one of its components is too long.
    #[error("{detail}")]
    TooLong {
        /// Which bound was exceeded.
        detail: String,
    },
    /// A component is a symbolic link or a reparse point, and this policy follows neither.
    #[error("{component} is a link, and resolution beneath an authorised directory follows none")]
    Link {
        /// The component that is a link.
        component: String,
    },
    /// A component is a directory on another mount, and resolution beneath an authority crosses
    /// none.
    #[error(
        "{component} is on a different mount from the authorised directory, and resolution \
         beneath one crosses no mount"
    )]
    CrossedMount {
        /// The component that is somewhere else.
        component: String,
    },
    /// The operation accepts only a name with nothing to resolve above it.
    #[error("{name} is not a single component, and this operation resolves nothing above one")]
    NotSingleComponent {
        /// The name that was given.
        name: String,
    },
    /// The name does not exist beneath the authorised directory.
    ///
    /// Reported the same way an unauthorised name is, so a caller cannot learn from the refusal
    /// whether something with that name exists.
    #[error("{component} is not beneath the authorised directory")]
    NotFound {
        /// The component that was not there.
        component: String,
    },
    /// The object could not be opened, or read to say what it is, for a reason the platform
    /// reported.
    ///
    /// A full disk, a read failure, a permission the operating system refused, a host too short of
    /// descriptors, processes or memory, or a directory's identity, mount or flush that the
    /// platform would not give. `component` is what failed: a name beneath the authorised
    /// directory, the path the authority was opened from where the authority itself could not be
    /// read, or the identity of a file that could not be examined again. It is not an authority
    /// refusal: `TransferError` reports it as a storage failure, and a caller that opened the root
    /// from an argument of its own decides what it is for its own callers.
    #[error("{component} could not be opened beneath the authorised directory: {detail}")]
    Unopenable {
        /// The component that failed.
        component: String,
        /// What the platform reported.
        detail: String,
    },
    /// The opened object is not the kind the policy permits.
    #[error("{detail}")]
    WrongKind {
        /// What was opened and what was required.
        detail: String,
    },
    /// The opened object's stable identity is not the one that was recorded.
    #[error("{detail}")]
    IdentityChanged {
        /// What was recorded and what was found.
        detail: String,
    },
    /// The handle belongs to another environment.
    #[error("this handle belongs to environment {holder}, not {named}")]
    WrongEnvironment {
        /// The environment the handle belongs to.
        holder: String,
        /// The environment that tried to use it.
        named: String,
    },
    /// A recursive removal stopped before it finished.
    ///
    /// What it removed before it stopped stays removed and nothing is put back. What is left
    /// includes the entry it stopped at, which is named. A directory whose name the removal took
    /// away, and that is still there under another name because something moved it in that
    /// moment, is left where it was moved, and the entry it stopped at is that directory's name.
    #[error(
        "the removal of {name} stopped at {stopped_at} after it had removed {removed} entries, and \
         what it removed is not put back: {reason}"
    )]
    RemovalStopped {
        /// The entry the removal was asked to take away.
        name: String,
        /// Where it stopped, relative to the directory the removal was asked of.
        stopped_at: String,
        /// How many entries it removed before it stopped.
        removed: u64,
        /// Why it stopped.
        reason: Box<Self>,
    },
}

/// A relative name validated for use beneath an authorised directory.
///
/// The only accepted separator is `/`. A backslash is a legal filename byte on Unix and a
/// separator on Windows, so accepting it would mean one name resolving two ways; it is refused
/// instead.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelativeName {
    text: String,
}

impl RelativeName {
    /// Validates a name for use beneath an authorised directory.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks.
    pub fn parse(name: &str) -> Result<Self, Escape> {
        if name.is_empty() {
            return Err(Escape::Empty);
        }
        if name.len() > MAX_RELATIVE_NAME_LEN {
            return Err(Escape::TooLong {
                detail: format!(
                    "a relative name is at most {MAX_RELATIVE_NAME_LEN} bytes, not {}",
                    name.len()
                ),
            });
        }
        if name.starts_with('/') || name.starts_with('\\') {
            return Err(Escape::NotRelative {
                name: name.to_owned(),
            });
        }
        // `C:` and `C:name` are both drive-relative on Windows, and a colon anywhere opens an
        // alternate data stream. Neither is a name beneath a directory.
        if name.contains(':') {
            return Err(Escape::NotRelative {
                name: name.to_owned(),
            });
        }
        if name.contains('\\') {
            return Err(Escape::ForbiddenByte {
                detail: "a backslash resolves two ways across platforms, so it is not a separator \
                         or a filename byte here"
                    .to_owned(),
            });
        }
        for component in name.split('/') {
            check_component(component)?;
        }
        Ok(Self {
            text: name.to_owned(),
        })
    }

    /// Returns the validated name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Returns the components, in order.
    #[must_use]
    pub fn components(&self) -> Vec<&str> {
        self.text.split('/').collect()
    }

    /// Returns true when the name is one component, with nothing to resolve above it.
    ///
    /// A one-component name is the strongest form this module offers: the open is a single
    /// directory-relative operation that nothing above it can redirect, and there is no
    /// intermediate resolution for a concurrent rename to interfere with. Every name this host
    /// gives its own payloads is one.
    #[must_use]
    pub fn is_single_component(&self) -> bool {
        !self.text.contains('/')
    }
}

impl std::fmt::Display for RelativeName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)
    }
}

/// Makes `attempt`, and on Windows makes it again while another program holds what it needs, as
/// [`kr_flush::retry_while_held`] says, with the caller's `unchanged` run before every attempt.
///
/// One that breaks ends the attempts with nothing done, and what it broke with is the answer. The
/// check and the attempts share the retry's bound.
fn attempted_while_unchanged<R>(
    mut unchanged: impl FnMut() -> ControlFlow<R>,
    mut attempt: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<ControlFlow<R>> {
    let mut refused = None;
    let made = kr_flush::retry_while_held(|| {
        if let ControlFlow::Break(refusal) = unchanged() {
            refused = Some(refusal);
            return Ok(());
        }
        attempt()
    });
    match refused {
        Some(refusal) => Ok(ControlFlow::Break(refusal)),
        None => made.map(|()| ControlFlow::Continue(())),
    }
}

/// Refuses a name with anything to resolve above it.
fn single_component(name: &RelativeName) -> Result<(), Escape> {
    if name.is_single_component() {
        Ok(())
    } else {
        Err(Escape::NotSingleComponent {
            name: name.as_str().to_owned(),
        })
    }
}

fn check_component(component: &str) -> Result<(), Escape> {
    if component.is_empty() {
        return Err(Escape::EmptyComponent);
    }
    if component == ".." {
        return Err(Escape::ParentSegment);
    }
    if component == "." {
        return Err(Escape::CurrentSegment);
    }
    if component.len() > MAX_COMPONENT_LEN {
        return Err(Escape::TooLong {
            detail: format!(
                "a component is at most {MAX_COMPONENT_LEN} bytes, not {}",
                component.len()
            ),
        });
    }
    if component.contains('\0') {
        return Err(Escape::ForbiddenByte {
            detail: "a component cannot contain a null byte".to_owned(),
        });
    }
    if let Some(character) = component.chars().find(|character| character.is_control()) {
        return Err(Escape::ForbiddenByte {
            detail: format!(
                "a component cannot contain the control character U+{:04X}",
                character as u32
            ),
        });
    }
    if let Some(character) = component
        .chars()
        .find(|character| FORBIDDEN_CHARACTERS.contains(character))
    {
        return Err(Escape::ForbiddenByte {
            detail: format!("Windows refuses {character} in a filename"),
        });
    }
    // Windows strips a trailing dot or space, so `report.` and `report` would name one file while
    // reading as two names. Refusing both keeps one name meaning one file everywhere.
    if component.ends_with('.') || component.ends_with(' ') {
        return Err(Escape::ForbiddenByte {
            detail: format!("{component} ends in a dot or a space, which Windows would strip"),
        });
    }
    if RESERVED_STEMS.contains(&device_stem(component).as_str()) {
        return Err(Escape::ReservedName {
            component: component.to_owned(),
        });
    }
    Ok(())
}

/// Returns the stem Windows would compare against its device names.
///
/// Everything from the first dot is dropped, surrounding space is dropped, and the superscript
/// digits Windows folds onto `1`, `2` and `3` are folded the same way. `NUL .txt` and `COM¹` name
/// devices; a comparison against the raw text would not say so.
fn device_stem(component: &str) -> String {
    component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim()
        .chars()
        .map(|character| match character {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// What kind of object a name is taken by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link or a reparse point, examined without following it.
    Link,
    /// Something else: a device, a socket, a named pipe.
    Other,
}

/// The stable filesystem identity of one object.
///
/// On Unix this is the device number and the inode. On Windows it is the volume serial number and
/// the file index, both read from an open handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectIdentity {
    /// The device or volume the object lives on.
    pub device: u64,
    /// The object's number within that device or volume.
    pub file_id: u64,
}

impl std::fmt::Display for ObjectIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.device, self.file_id)
    }
}

/// Returns the wire form of one filesystem identity: both numbers, unchanged.
#[must_use]
pub const fn wire_identity(identity: ObjectIdentity) -> FilesystemIdentity {
    FilesystemIdentity {
        device: U64::new(identity.device),
        file_id: U64::new(identity.file_id),
    }
}

/// Returns the identity a wire form names: the inverse of [`wire_identity`].
#[must_use]
pub const fn identity_from_wire(wire: FilesystemIdentity) -> ObjectIdentity {
    ObjectIdentity {
        device: wire.device.get(),
        file_id: wire.file_id.get(),
    }
}

/// How many parents a chain of identities climbs at most.
pub const MAX_CLIMB: usize = 256;

/// Why no chain of identities could be made for a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainStop {
    /// Nothing of the path opens, or a directory on the way cannot be looked at.
    NothingOpens,
    /// The climb above the directory stopped before the top: a step above it failed, or the climb
    /// made as many parents as it goes up. A step fails for a parent that does not open, and for
    /// a parent with the directory's own identity that cannot be shown to be the top: a host that
    /// does not report mounts, a root that a later mount covers (after a bind of `/` onto `/` every
    /// climb of the process stops), a mount that was taken off while a directory in it is held, a
    /// directory held from outside the process's root, and a failed open of `/`, for example at the
    /// limit of open files.
    ClimbStopped,
}

/// The identities of a directory and of every parent above it, nearest first, with the directory
/// each of them was read from.
#[derive(Debug)]
pub struct ReadChain {
    identities: Vec<ObjectIdentity>,
    directories: Vec<Dir>,
}

impl ReadChain {
    /// Returns the identities, nearest first: the directory the climb began at, then each parent.
    #[must_use]
    pub fn identities(&self) -> &[ObjectIdentity] {
        &self.identities
    }

    /// Returns the identities and the directories they were read from, in the same order.
    #[must_use]
    pub fn into_parts(self) -> (Vec<ObjectIdentity>, Vec<Dir>) {
        (self.identities, self.directories)
    }
}

/// What one step of a climb found above a directory.
enum Climb {
    /// The directory above, with its identity.
    Above(Dir, ObjectIdentity),
    /// The directory climbed from is the top: nothing is above it.
    Top,
}

/// A step of a climb that could not be made.
struct StepFailed;

/// Reads the identity of a directory the caller holds and of every parent above it, nearest first,
/// each parent opened from the handle of the directory below it. A rename above the directory
/// while this climbs can change the parents that are read after it: the handle names the folder it
/// was opened on, and each step reads what is above the folder the step before it opened. The one
/// name the climb reads is `/`, at the top, which names this process's root and which no rename
/// changes; any other step that fails stops the climb, and what is above the directory is not named.
///
/// The chain is the ancestry that `..` shows from the held directory, on file systems whose
/// directory identities are stable and unique. A directory that a mount shows twice in a row (a
/// folder bound onto its own child) stands twice, and the chain keeps every repeat, in order. It is
/// not the ancestry of the source side of a bind: a tree that a bind shows at another place leaves
/// out what stands above it on the disk. A directory, its parent and `/` that share one identity
/// inside the mount of `/` (a file system whose object numbers are not unique) still pass as the
/// top.
///
/// # Errors
///
/// Returns [`ChainStop::NothingOpens`] when the directory's own identity cannot be read, and
/// [`ChainStop::ClimbStopped`] when a step above it fails or the climb makes [`MAX_CLIMB`] parents
/// and does not reach the top.
pub fn identity_chain_from(start: Dir) -> Result<ReadChain, ChainStop> {
    let first = directory_identity(&start, Path::new("the start directory"))
        .map_err(|_| ChainStop::NothingOpens)?;
    let mut identities = vec![first];
    let mut directories = vec![start];
    let mut here = first;
    let mut at_the_top = false;
    // One pass more than the parents: the last of them is the one that finds the top above itself.
    for _step in 0..=MAX_CLIMB {
        #[cfg(feature = "testing")]
        if testing::before_a_climb_step(first, _step) {
            return Err(ChainStop::ClimbStopped);
        }
        let Some(below) = directories.last() else {
            return Err(ChainStop::NothingOpens);
        };
        match climb_step(below, here) {
            Ok(Climb::Above(above, identity)) => {
                identities.push(identity);
                directories.push(above);
                here = identity;
            }
            Ok(Climb::Top) => {
                at_the_top = true;
                break;
            }
            Err(StepFailed) => return Err(ChainStop::ClimbStopped),
        }
    }
    // A chain that stopped short of the top names only part of what is above the directory.
    if !at_the_top {
        return Err(ChainStop::ClimbStopped);
    }
    Ok(ReadChain {
        identities,
        directories,
    })
}

/// One step of a climb: opens the directory above `here` from `here`'s own handle, with the rights
/// a start is opened with: the right to search it and no other, so a parent that may be searched
/// and not read is climbed through. A parent that does not open from the handle below it says
/// nothing of what is above it, and no name is tried instead: the step fails and the climb that
/// made it places nothing.
///
/// A parent with the directory's own identity is the top of the climb only when `/` is that same
/// directory. Otherwise it is a directory a mount shows twice (a folder mounted onto its own
/// child has itself for a parent), or no top at all. On Linux the mounts of the directory and of
/// its parent are read first: when they differ the parent is a directory above, and the chain holds
/// its identity a second time; when they are the same, the directory is the top only if `/` opens
/// to the same identity in the same mount. A host that does not report mounts cannot tell, and
/// the step fails. Other Unix systems compare with `/` alone: their lookup keeps `..` in place
/// only at the process's root and at the root of the system, and at the root of any other mount it
/// goes to the covered folder, so no mount shows a folder as its own parent there. That is the
/// lookup and not a change of device: volumes of one container can report one device, and a file
/// system that shows another folder under a folder's own device is a limit that has not been
/// verified. `/` is the one name this climb reads, and it names this process's root. A step that
/// fails stops the climb.
#[cfg(unix)]
fn climb_step(here: &Dir, here_identity: ObjectIdentity) -> Result<Climb, StepFailed> {
    use std::os::fd::AsFd as _;

    let held = rustix::fs::openat(
        here.as_fd(),
        "..",
        search_only() | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|_| StepFailed)?;
    let above = Dir::from_std_file(std::fs::File::from(held));
    let identity = directory_identity(&above, Path::new("..")).map_err(|_| StepFailed)?;
    #[cfg(feature = "testing")]
    let identity = testing::parent_identity(here_identity, identity);
    if identity != here_identity {
        return Ok(Climb::Above(above, identity));
    }
    #[cfg(target_os = "linux")]
    let here_mount = {
        let here_mount = mount_in_a_climb(here, here_identity)?;
        if here_mount != mount_in_a_climb(&above, here_identity)? {
            return Ok(Climb::Above(above, identity));
        }
        here_mount
    };
    let (root, root_identity) = open_the_root(here_identity)?;
    if root_identity != here_identity {
        return Err(StepFailed);
    }
    #[cfg(target_os = "linux")]
    if mount_in_a_climb(&root, here_identity)? != here_mount {
        return Err(StepFailed);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = root;
    Ok(Climb::Top)
}

/// Opens `/` with the rights a start is opened with, and reads its identity. `_here_identity` is
/// the identity of the directory the step is made from, which a test keys its replacement by.
#[cfg(unix)]
fn open_the_root(_here_identity: ObjectIdentity) -> Result<(Dir, ObjectIdentity), StepFailed> {
    let opened = rustix::fs::open(
        "/",
        search_only() | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    );
    #[cfg(feature = "testing")]
    let opened = testing::root_opened(_here_identity, opened);
    let root = Dir::from_std_file(std::fs::File::from(opened.map_err(|_| StepFailed)?));
    let identity = directory_identity(&root, Path::new("/")).map_err(|_| StepFailed)?;
    Ok((root, identity))
}

/// Reads the mount a directory of a climb was resolved through. A host that does not report it
/// fails the step: nothing is read in its place. `_here_identity` is the identity of the directory
/// the step is made from, which a test keys its replacement by.
#[cfg(target_os = "linux")]
fn mount_in_a_climb(
    directory: &Dir,
    _here_identity: ObjectIdentity,
) -> Result<MountId, StepFailed> {
    let read = mount_of(directory, "a directory of the climb");
    #[cfg(feature = "testing")]
    let read = testing::mount_read(_here_identity, read);
    read.map_err(|_| StepFailed)
}

/// One step of a climb: this platform does not open a directory's parent from its handle, so the
/// path the handle reports is read, its parent is opened by that path, and the parent's own path
/// must be the held handle's without its last component. A path that cannot be read stops the
/// climb.
#[cfg(windows)]
fn climb_step(here: &Dir, _here_identity: ObjectIdentity) -> Result<Climb, StepFailed> {
    use std::os::windows::io::AsHandle as _;

    let held = crate::windows::final_path(here.as_handle()).map_err(|_| StepFailed)?;
    let Some(parent) = held.parent() else {
        return Ok(Climb::Top);
    };
    let above =
        Dir::open_ambient_dir(parent, cap_std::ambient_authority()).map_err(|_| StepFailed)?;
    let identity = directory_identity(&above, parent).map_err(|_| StepFailed)?;
    let named = crate::windows::final_path(above.as_handle()).map_err(|_| StepFailed)?;
    if named != parent {
        return Err(StepFailed);
    }
    Ok(Climb::Above(above, identity))
}

/// What a start directory is held as: on Unix the descriptor the worker keeps for its change into
/// the directory, on Windows the directory itself.
#[cfg(unix)]
pub type StartDirectory = std::os::fd::OwnedFd;

/// What a start directory is held as: on Unix the descriptor the worker keeps for its change into
/// the directory, on Windows the directory itself.
#[cfg(windows)]
pub type StartDirectory = Dir;

/// Opens a directory for the one thing a start does with it, which is to enter it.
///
/// Entering a directory needs the right to search it and not the right to list it, so it is not
/// opened for reading: a directory that can be entered and not listed is one a shell can start in.
/// The daemon and the worker open a start with this function and no other, so both need the same
/// rights for it.
///
/// # Errors
///
/// Returns the operating system's error when the directory does not open or may not be entered.
#[cfg(unix)]
pub fn open_start_directory(path: &Path) -> std::io::Result<StartDirectory> {
    let directory = rustix::fs::open(
        path,
        search_only() | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    // A descriptor opened for the path alone needs no right to search the directory, and the
    // child's change into it would fail later, in the child, with an error that names no
    // directory. The right is asked of the system here, before the child that enters it exists.
    // The plain check is made, which goes by the real ids: the worker is not a set-user-id
    // program, so they are the ids the child's change into the directory goes by. The check by the
    // effective ids is a newer system call (Linux 5.8), which a filter of system calls may refuse
    // outright and so fail every start.
    #[cfg(target_os = "linux")]
    rustix::fs::accessat(
        &directory,
        ".",
        rustix::fs::Access::EXEC_OK,
        rustix::fs::AtFlags::empty(),
    )?;
    Ok(directory)
}

/// Opens a directory for the one thing a start does with it, which is to enter it.
///
/// The directory is opened the way [`AuthorisedDirectory::open_root`] opens it: with backup
/// semantics, with read and write sharing and never with delete sharing.
///
/// # Errors
///
/// Returns the operating system's error when the directory does not open.
#[cfg(windows)]
pub fn open_start_directory(path: &Path) -> std::io::Result<StartDirectory> {
    Dir::open_ambient_dir(path, cap_std::ambient_authority())
}

/// The flags a directory is opened with when it is only entered: the right to search it and no
/// other on Linux and on Apple systems. Any other Unix target opens it with `O_RDONLY`, which also
/// needs the right to read it.
#[cfg(unix)]
fn search_only() -> rustix::fs::OFlags {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::OFlags::PATH
    }
    #[cfg(target_vendor = "apple")]
    {
        rustix::fs::OFlags::from_bits_retain(libc::O_SEARCH as _)
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    {
        rustix::fs::OFlags::RDONLY
    }
}

/// Makes a directory the climb can read from a start directory the caller keeps: a copy of its
/// descriptor on Unix, a copy of its handle on Windows. The caller's own stays what it was.
///
/// # Errors
///
/// Returns the operating system's error when the descriptor cannot be copied.
pub fn dir_from_descriptor(start: &StartDirectory) -> std::io::Result<Dir> {
    #[cfg(unix)]
    {
        Ok(Dir::from_std_file(std::fs::File::from(start.try_clone()?)))
    }
    #[cfg(windows)]
    {
        start.try_clone()
    }
}

/// Returns the directory a session that names none starts in, which the daemon and the worker both
/// ask: the root on Unix and, on Windows, the root of the volume the system's Windows directory is
/// on, which the process's own environment cannot change and which is read once.
///
/// # Errors
///
/// Returns an error when the system cannot say where its Windows directory is. No other folder
/// stands in for the answer: a daemon and a worker that fell back to different ones would place a
/// session where its shell did not start. A session that names its own folder never asks.
pub fn default_start_directory() -> std::io::Result<PathBuf> {
    #[cfg(feature = "testing")]
    if testing::default_start_query_fails() {
        return Err(default_start_unknown(testing::QUERY_ERROR));
    }
    #[cfg(unix)]
    {
        Ok(PathBuf::from("/"))
    }
    #[cfg(windows)]
    {
        crate::windows::system_volume_root()
    }
}

/// The refusal of a session that names no folder when the system did not say where its Windows
/// directory is, in the words a person reads: what is not known, why a start with no named folder
/// cannot go on, and that a start with a named folder can.
#[cfg(any(windows, feature = "testing"))]
fn default_start_unknown(code: i32) -> std::io::Error {
    std::io::Error::other(format!(
        "the system did not name the folder it is installed in (error {code}), so the folder a \
         session starts in when none is named cannot be known; a start that names a folder \
         still works"
    ))
}

/// Gives the root of the volume the system's Windows directory is on, from the answer the first
/// ask got, which `cell` keeps: the system is asked once, and a failed answer is kept as the
/// failure, so that a later ask gets the same error and never another folder in its place.
#[cfg(any(windows, test))]
pub(crate) fn start_root_once(
    cell: &std::sync::OnceLock<std::result::Result<PathBuf, i32>>,
    ask: impl FnOnce() -> std::result::Result<PathBuf, i32>,
) -> std::io::Result<PathBuf> {
    cell.get_or_init(|| {
        Ok(ask().map_or_else(
            |_| PathBuf::from("\\"),
            |directory| directory.components().take(2).collect(),
        ))
    })
    .clone()
    .map_err(default_start_unknown)
}

/// Which mount an opened directory was resolved through.
///
/// Two parts, because one platform answers more than another. Linux names the mount itself, which
/// is what sees a bind mount: a second mount of one filesystem shares its device with the first,
/// so a device number alone would call the two the same place. Everywhere else the device is the
/// whole of what a host can say, and it still sees a mount of another filesystem. Both are
/// compared, so neither answer is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MountId {
    mount: u64,
    device: u64,
}

impl std::fmt::Display for MountId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.mount, self.device)
    }
}

/// What an opened object may be used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectPolicy {
    /// A regular file this host created and is the only namer of.
    ///
    /// A second hard link means something else under this account has taken a name for the host's
    /// own payload file, which is refused rather than written to.
    HostOwnedFile,
    /// A regular file the host reads but did not create.
    ///
    /// Multiple links are accepted: a hard link is a name inside the directory rather than a path
    /// that leaves it, and content reachable under another name is not something path authority
    /// can decide.
    ReadableFile,
}

#[cfg(target_os = "macos")]
pub use crate::apple::AppleAcl;

/// An access-control list read from or applied to a file descriptor.
///
/// Each platform stores an access-control list differently. On Apple platforms it lives beside
/// the mode bits in the platform's extended ACL system, manipulated through descriptors via libc.
/// On Linux it is a POSIX ACL stored in the `system.posix_acl_access` extended attribute. On
/// Windows it is the object's discretionary list, read and written through the handle itself.
/// A file whose protection is its mode bits alone carries [`AccessControl::None`].
///
/// Every Windows object has a list, so a reading there is always `AccessControl::Windows`, even
/// when every entry in it came from the directory above; [`AccessControl::has_entries`] is what
/// answers whether the object carries protection of its own. Written to a Windows object,
/// [`AccessControl::None`] means "take the object's own entries off it", which leaves it with
/// exactly what the directory above it gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessControl {
    /// The file carries no access-control list beyond its mode bits.
    None,
    /// An Apple extended access-control list validated native binary representation.
    #[cfg(target_os = "macos")]
    Apple(AppleAcl),
    /// A POSIX access-control list raw attribute bytes on Linux.
    #[cfg(target_os = "linux")]
    Posix(Vec<u8>),
    /// A Windows discretionary list: whether it is protected, and the entries of its own.
    #[cfg(windows)]
    Windows(crate::windows::WindowsAcl),
    /// A platform whose access-control lists this host does not know how to read or verify.
    ///
    /// Note: `AccessControl::Unsupported.has_entries()` returns `false`, but that does not prove
    /// absence of access-control protection.
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Unsupported,
}

/// The account a file belongs to.
///
/// A list says what a named account may do, and it says the rest of what it says about *the file's
/// own* account: change it, and the same list admits different people. So a replacement that
/// carries a list carries this too, or it is not the same protection.
///
/// One type on every platform, because the apply carries one field and compares it once. On Unix
/// it is the user and the group; on Windows it is the owning security identifier, compared by
/// identity rather than by its text.
#[derive(Clone, Debug)]
pub struct FileOwner {
    /// The user the file belongs to.
    #[cfg(unix)]
    pub user: u32,
    /// The group the file belongs to.
    #[cfg(unix)]
    pub group: u32,
    /// The account the object belongs to.
    #[cfg(windows)]
    account: crate::windows::Sid,
}

#[cfg(windows)]
impl FileOwner {
    /// Returns the account the object belongs to.
    #[must_use]
    pub const fn account(&self) -> &crate::windows::Sid {
        &self.account
    }

    /// Builds an owner from one account.
    #[must_use]
    pub fn from_account(account: crate::windows::Sid) -> Self {
        Self { account }
    }
}

impl PartialEq for FileOwner {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.user == other.user && self.group == other.group
        }
        #[cfg(windows)]
        {
            self.account == other.account
        }
        // A platform with no owner this host reads has no two owners it can call the same.
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (self, other);
            false
        }
    }
}

impl Eq for FileOwner {}

impl AccessControl {
    /// Returns true when this represents a file carrying an access-control list beyond mode bits.
    ///
    /// Note that on unsupported platforms, this returns `false` because no access-control entries
    /// could be parsed, not because the underlying file is guaranteed to carry no access control.
    #[must_use]
    pub fn has_entries(&self) -> bool {
        match self {
            Self::None => false,
            #[cfg(target_os = "macos")]
            Self::Apple(acl) => acl.has_entries() || acl.has_flags(),
            #[cfg(target_os = "linux")]
            Self::Posix(_) => true,
            #[cfg(windows)]
            Self::Windows(acl) => acl.has_entries(),
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            Self::Unsupported => false,
        }
    }
}

impl ObjectPolicy {
    fn check(self, metadata: &cap_std::fs::Metadata, what: &str) -> Result<(), Escape> {
        if !metadata.is_file() {
            return Err(Escape::WrongKind {
                detail: format!("{what} is not a regular file"),
            });
        }
        if matches!(self, Self::HostOwnedFile) && metadata.nlink() != 1 {
            return Err(Escape::WrongKind {
                detail: format!(
                    "{what} has {} names; a payload file this host created has one",
                    metadata.nlink()
                ),
            });
        }
        Ok(())
    }
}

/// An opened directory that authorises what lies beneath it.
#[derive(Debug)]
pub struct AuthorisedDirectory {
    environment_id: EnvironmentId,
    directory: Dir,
    identity: ObjectIdentity,
    /// The mount this authority is confined to, when a caller asked for that rule. Absent means
    /// no name resolved beneath this directory is compared with a mount at all.
    mount: Option<MountId>,
    /// The path the directory was opened from. Diagnostics only: the handle is the authority, and
    /// re-resolving this path would let a rename hand the grant to an unrelated tree.
    display: PathBuf,
}

impl AuthorisedDirectory {
    /// Opens a directory as an authority for one environment.
    ///
    /// The path is resolved once, here, with the process's ambient authority. Everything after
    /// this point is relative to the handle.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the directory cannot be opened, or [`Escape::Link`]
    /// when the path names a link.
    pub fn open_root(environment_id: EnvironmentId, path: &Path) -> Result<Self, Escape> {
        let ambient = cap_std::ambient_authority();
        let directory = Dir::open_ambient_dir(path, ambient).map_err(|error| {
            if is_link_errno(&error) {
                Escape::Link {
                    component: path.display().to_string(),
                }
            } else {
                Escape::Unopenable {
                    component: path.display().to_string(),
                    detail: error.to_string(),
                }
            }
        })?;
        Self::from_handle(environment_id, directory, path.to_path_buf())
    }

    /// Wraps a directory handle a caller already holds.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the handle's identity cannot be read.
    pub fn from_handle(
        environment_id: EnvironmentId,
        directory: Dir,
        display: PathBuf,
    ) -> Result<Self, Escape> {
        let identity = directory_identity(&directory, &display)?;
        Ok(Self {
            environment_id,
            directory,
            identity,
            mount: None,
            display,
        })
    }

    /// Returns this authority with the one-mount rule on it, and every authority it hands out.
    ///
    /// What the rule is for: a mount is the other way a path reaches content the path does not
    /// name, and unlike a link nothing in the path itself says so. A caller that has to read the
    /// tree it named, rather than whatever has since been grafted into it, asks for this and gets
    /// a refusal instead of the other tree's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when this host will not say which mount the directory was
    /// resolved through. The rule is refused rather than approximated: a comparison that cannot
    /// tell two mounts apart would answer every question with yes.
    pub fn confined_to_one_mount(mut self) -> Result<Self, Escape> {
        self.mount = Some(mount_of(
            &self.directory,
            &self.display.display().to_string(),
        )?);
        Ok(self)
    }

    /// Returns the environment this authority belongs to.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Returns the identity recorded when the directory was opened.
    #[must_use]
    pub const fn identity(&self) -> ObjectIdentity {
        self.identity
    }

    /// Returns a second authority over the same open directory, with the same rule on it.
    ///
    /// The handle is duplicated, not reopened: two authorities over one object, which is what a
    /// caller needs when one of them is going to be consumed and the object must stay reachable.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the handle cannot be duplicated.
    pub fn try_clone(&self) -> Result<Self, Escape> {
        let handle = self
            .directory
            .try_clone()
            .map_err(|error| Escape::Unopenable {
                component: self.display.display().to_string(),
                detail: error.to_string(),
            })?;
        let held = Self::from_handle(self.environment_id, handle, self.display.clone())?;
        if self.mount.is_some() {
            return held.confined_to_one_mount();
        }
        Ok(held)
    }

    /// Opens the directory this one is **in**, from this one's own handle.
    ///
    /// The one operation here that goes upward, and it goes upward the same way everything else
    /// goes downward: through the handle. A caller that has to account for something a name leads
    /// to above its own root walks there rather than resolving a path from outside, so what it
    /// reaches is the directory this object is actually in rather than whatever the name it was
    /// opened under leads to now. At the root of a filesystem this is that root again, which is
    /// how a caller knows the climb has ended.
    ///
    /// The authority that comes back is **not** confined, whatever this one is: the mount rule is
    /// about a tree, and the directory above a tree is outside it. A caller that comes back down
    /// into its tree confines again from the object it recognises.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the parent cannot be opened, and on a platform that
    /// does not open a directory's parent from its own handle.
    pub fn parent(&self) -> Result<Self, Escape> {
        let held = parent_of(&self.directory, &self.display.display().to_string())?;
        let mut display = self.display.clone();
        display.push("..");
        Self::from_handle(self.environment_id, held, display)
    }

    /// Returns the mount this authority is confined to, when it is confined to one.
    #[must_use]
    pub const fn mount(&self) -> Option<MountId> {
        self.mount
    }

    /// Returns the path the directory was opened from, for diagnostics.
    #[must_use]
    pub fn display_path(&self) -> &Path {
        &self.display
    }

    /// Returns the underlying handle.
    #[must_use]
    pub const fn handle(&self) -> &Dir {
        &self.directory
    }

    /// Refuses a caller from another environment.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::WrongEnvironment`] when the identities differ.
    pub fn check_environment(&self, environment_id: EnvironmentId) -> Result<(), Escape> {
        if environment_id == self.environment_id {
            Ok(())
        } else {
            Err(Escape::WrongEnvironment {
                holder: self.environment_id.to_string(),
                named: environment_id.to_string(),
            })
        }
    }

    /// Checks that this handle still names the object whose identity was recorded.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::IdentityChanged`] when it does not.
    pub fn revalidate(&self) -> Result<(), Escape> {
        let found = directory_identity(&self.directory, &self.display)?;
        if found == self.identity {
            Ok(())
        } else {
            Err(Escape::IdentityChanged {
                detail: format!(
                    "the authorised directory was {}, and this handle now names {found}",
                    self.identity
                ),
            })
        }
    }

    /// Checks that this handle names the object whose identity was read earlier in this run, by
    /// its device and its inode.
    ///
    /// What a store recorded before a restart is checked by [`Self::check_recorded`] instead,
    /// because a device number does not outlive the mounting it was read under.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::IdentityChanged`] when the identities differ.
    pub fn check_identity(&self, expected: ObjectIdentity) -> Result<(), Escape> {
        if expected == self.identity {
            Ok(())
        } else {
            Err(Escape::IdentityChanged {
                detail: format!(
                    "this authority was recorded for {expected} and now names {}",
                    self.identity
                ),
            })
        }
    }

    /// Returns the identity of the filesystem this directory is on.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the handle cannot be asked.
    pub fn filesystem(&self) -> Result<FilesystemId, Escape> {
        filesystem_of(&self.directory).map_err(|error| Escape::Unopenable {
            component: self.display.display().to_string(),
            detail: format!("the filesystem this directory is on could not be read: {error}"),
        })
    }

    /// Returns this directory's identity as a store records it: the object, and the filesystem it
    /// is on.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the handle cannot be asked.
    pub fn recorded(&self) -> Result<RecordedIdentity, Escape> {
        Ok(RecordedIdentity {
            object: self.identity,
            filesystem: Some(self.filesystem()?),
        })
    }

    /// Checks that this handle names the directory whose identity a store recorded earlier, and
    /// says what the record is to become when it is the same directory.
    ///
    /// This is what a directory reopened after a restart is checked against, and the one rule every
    /// service that persists a directory's identity applies: a rename, a case alias or a
    /// replacement directory at the same path finds a different object and is refused, and so is a
    /// different filesystem that gives the directory at that place the recorded inode, which a copy
    /// of the disk or a filesystem built in the same order does. [`crate::filesystem`] states how
    /// the decision is made and what identifies a filesystem on each platform.
    ///
    /// A device number names one mounting of a filesystem and not the filesystem: a container's
    /// root filesystem comes back under another number when the container starts again after
    /// another has started, and so does a volume that is attached again. The directory found under
    /// another number is the recorded one when it is on the recorded filesystem and on the
    /// filesystem of the directory above it, which a mount over it is not, and the answer says what
    /// the record becomes ([`Settled::Revised`]) for the holder to write where it keeps it.
    ///
    /// A record written before filesystems were recorded holds none. It is decided as it was
    /// before: by the exact device number and inode, or by the inode on the filesystem of the
    /// directory above it, and the filesystem found becomes its record.
    ///
    /// What this settles is that the directory is the recorded object on the recorded filesystem.
    /// A directory on a filesystem that reports no identity of its own is decided by the numbers
    /// alone, which a filesystem built in the same order matches. The directory itself being a
    /// mount point, which is the root of its own filesystem and has the inode every such root has,
    /// is refused.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::IdentityChanged`] when it is not the recorded directory, and
    /// [`Escape::Unopenable`] when the handle cannot be asked which filesystem it is on, or when
    /// the directory is under another device number and the device of the directory above it, which
    /// decides whether that is a new number or a mount, cannot be read. A read that failed is not
    /// an answer about the directory, so it is not reported as another directory.
    pub fn check_recorded(&self, expected: RecordedIdentity) -> Result<Settled, Escape> {
        let filesystem = self.filesystem()?;
        settle(expected, self.identity, filesystem, || {
            device_above(&self.directory, &self.display.display().to_string())
        })?
        .ok_or_else(|| Escape::IdentityChanged {
            detail: format!(
                "this authority was recorded for {expected} on {}, and now names {} on {}",
                describe_filesystem(expected.filesystem),
                self.identity,
                describe_filesystem(Some(filesystem))
            ),
        })
    }

    /// Checks that this directory's access rules still meet the policy.
    ///
    /// The rules are read from the opened handle rather than from the path, so what is checked is
    /// the directory this authority holds and not whatever the name resolves to now.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::WrongKind`] when the rules do not meet the policy, and
    /// [`Escape::Unopenable`] when they cannot be read.
    pub fn check_privacy(&self, privacy: Privacy) -> Result<(), Escape> {
        owner_only(
            &self.directory,
            &self.display.display().to_string(),
            privacy,
        )
    }

    /// Opens a subdirectory as an authority of its own, following no link.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks, or the open failure.
    pub fn subdirectory(&self, name: &RelativeName) -> Result<Self, Escape> {
        let (above, leaf) = self.descend(name)?;
        let directory = open_step(&above, &leaf, name.as_str())?;
        let mut display = self.display.clone();
        for component in name.components() {
            display.push(component);
        }
        let child = Self::from_handle(self.environment_id, directory, display)?;
        // The mount of what was opened, rather than of the prefix that was checked and let go: a
        // name mounted over between the two resolutions is refused here. The rule travels with the
        // authority, so everything the caller reaches through this one carries it too.
        self.confine_like_me(child, name.as_str())
    }

    /// Creates a subdirectory, owner-only, and opens it as an authority of its own.
    ///
    /// An existing directory is opened rather than replaced; an existing non-directory is refused.
    /// Every component is created and opened against this directory's own handle with the
    /// accumulated path, so the boundary is this directory at every step.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks, or the create or open failure.
    pub fn create_subdirectory(&self, name: &RelativeName) -> Result<Self, Escape> {
        // One component, so this directory's own handle is the whole resolution. A creation is the
        // operation a later refusal cannot undo, so a caller that wants a tree creates each level
        // against the authority the level above it returned rather than naming a path.
        single_component(name)?;
        let component = name.as_str();
        check_component(component)?;
        match create_owner_only_directory(&self.directory, component) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(Escape::Unopenable {
                    component: component.to_owned(),
                    detail: error.to_string(),
                });
            }
        }
        let child = open_directory(&self.directory, component)?;
        // A directory beneath a boundary inherits the boundary's owner entry on Windows by design,
        // so what is checked here is the accounts its list names.
        owner_only(&child, component, Privacy::OwnerOnly)?;
        // The entry that names the new directory is durable before anything inside it is created,
        // so a power loss cannot leave a payload in a directory the parent forgot.
        self.sync(NameKind::Directory)?;
        let mut display = self.display.clone();
        display.push(component);
        let child = Self::from_handle(self.environment_id, child, display)?;
        self.confine_like_me(child, component)
    }

    /// Creates a subdirectory where nothing was, owner-only, and opens it as an authority of its
    /// own when it meets `privacy`.
    ///
    /// Unlike [`Self::create_subdirectory`], a name that is already taken is refused rather than
    /// opened: a caller that is about to stage something needs a directory it made, not one that
    /// was waiting at the name. The directory that is opened has to be empty, because one that
    /// holds something is not the one this call made but one put over it between the creation
    /// and the open. It is then asked `privacy` through the handle just opened. One that fails is
    /// taken away again only while it is empty and only while its name still holds it, so
    /// anything another account managed to put inside it in the meantime stays exactly where it
    /// is, and the refusal is returned either way.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks, the creation failure, which includes the name
    /// already being taken, or the refusal `privacy` gives.
    pub fn create_new_subdirectory(
        &self,
        name: &RelativeName,
        privacy: Privacy,
    ) -> Result<Self, Escape> {
        single_component(name)?;
        let component = name.as_str();
        check_component(component)?;
        create_owner_only_directory(&self.directory, component).map_err(|error| {
            Escape::Unopenable {
                component: component.to_owned(),
                detail: error.to_string(),
            }
        })?;
        let opened = open_directory(&self.directory, component)?;
        let mut display = self.display.clone();
        display.push(component);
        let child = Self::from_handle(self.environment_id, opened, display)?;
        // The creation and the open are two calls, and whoever may write in this directory can
        // put a directory of their own over the new one between them. A directory this call made
        // holds nothing, so one that holds something is not it: it is refused, and nothing in it
        // is touched. An empty one that took its place holds nothing of anybody's either, and it
        // meets the same questions as the one this call made.
        if !entry_names(&child.directory, component)?.is_empty() {
            return Err(Escape::IdentityChanged {
                detail: format!(
                    "{component} held something when it was opened, so it is not the directory \
                     this call made; nothing in it is touched"
                ),
            });
        }
        if let Err(refusal) = owner_only(&child.directory, component, privacy) {
            // Nothing this host staged is inside yet, but the directory was not what the caller
            // needs, so something else may be: only an empty directory goes.
            let _ = remove_empty(
                &self.directory,
                OsStr::new(component),
                child,
                component,
                false,
            );
            return Err(refusal);
        }
        // The entry that names the new directory is durable before anything inside it is created.
        self.sync(NameKind::Directory)?;
        self.confine_like_me(child, component)
    }

    /// Opens a descendant for reading, refusing every link on the way.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name or the object breaks.
    pub fn open_read(
        &self,
        name: &RelativeName,
        policy: ObjectPolicy,
    ) -> Result<AuthorisedFile, Escape> {
        let (above, leaf) = self.descend(name)?;
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        no_wait(&mut options);
        let file = open_object_as(&above, &leaf, name.as_str(), &options)?;
        let opened = AuthorisedFile::adopt(self.environment_id, file, name.as_str(), policy)?;
        // The handle the bytes will come from, on the mount this authority is confined to. A
        // directory checked and then mounted over is not reachable from here, because the open
        // above happened in the directory the descent is holding; what this catches is the last
        // component itself being somewhere else.
        if let Some(mount) = self.mount
            && mount_of_file(opened.handle(), name.as_str())? != mount
        {
            return Err(Escape::CrossedMount {
                component: name.as_str().to_owned(),
            });
        }
        Ok(opened)
    }

    /// Creates a descendant exclusively, refusing every link on the way.
    ///
    /// The file is created with owner-only permissions where the platform has them, and never with
    /// an executable bit. An existing name is refused rather than truncated.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks, or the create failure.
    pub fn create_new(&self, name: &RelativeName) -> Result<AuthorisedFile, Escape> {
        // One component, so this directory's own handle is the whole resolution. A creation is the
        // one operation a later refusal cannot undo, so it never depends on a prefix that could
        // have been replaced between being checked and being resolved.
        single_component(name)?;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        no_wait(&mut options);
        new_file_access(&mut options);
        let file = match self.directory.open_with(name.as_str(), &options) {
            Ok(file) => {
                refuse_reparse_file(&file, name.as_str())?;
                file
            }
            // A directory can give this account the right to write files and not the right to
            // decide who they belong to, and an open that asks for what it may not have is refused
            // outright. The creation is made again without that one right rather than failing: a
            // copy that cannot be given away can still be written and still take a destination's
            // list, and a destination whose account it then cannot reproduce is one the caller
            // leaves exactly as it was. Nothing was created by the refused attempt.
            Err(error)
                if error.kind() == std::io::ErrorKind::PermissionDenied
                    && new_file_access_without_owner(&mut options) =>
            {
                open_object(&self.directory, name.as_str(), &options)?
            }
            Err(error) => return Err(classify_file(&self.directory, name.as_str(), &error)),
        };
        let opened = AuthorisedFile::adopt(
            self.environment_id,
            file,
            name.as_str(),
            ObjectPolicy::HostOwnedFile,
        )?;
        Ok(opened)
    }

    /// Opens a descendant this host created, for reading and writing.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name or the object breaks.
    pub fn open_write(&self, name: &RelativeName) -> Result<AuthorisedFile, Escape> {
        // One component, for the same reason a creation is: what is written cannot be unwritten.
        single_component(name)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).follow(FollowSymlinks::No);
        no_wait(&mut options);
        let file = open_object(&self.directory, name.as_str(), &options)?;
        let opened = AuthorisedFile::adopt(
            self.environment_id,
            file,
            name.as_str(),
            ObjectPolicy::HostOwnedFile,
        )?;
        if let Some(mount) = self.mount
            && mount_of_file(opened.handle(), name.as_str())? != mount
        {
            return Err(Escape::CrossedMount {
                component: name.as_str().to_owned(),
            });
        }
        Ok(opened)
    }

    /// Reports what kind of object a descendant is, without following a link to find out.
    ///
    /// A caller that has to distinguish "it is not there" from "the storage would not say" needs
    /// both answers, which is why this reports the refusal rather than a boolean.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::NotFound`] when the name is absent, or the storage failure when the
    /// platform would not answer.
    pub fn probe(&self, name: &RelativeName) -> Result<ObjectKind, Escape> {
        let (above, leaf) = self.descend(name)?;
        match above.symlink_metadata(&leaf) {
            Ok(metadata) => {
                let kind = metadata.file_type();
                Ok(if kind.is_symlink() {
                    ObjectKind::Link
                } else if kind.is_dir() {
                    ObjectKind::Directory
                } else if kind.is_file() {
                    ObjectKind::File
                } else {
                    ObjectKind::Other
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Escape::NotFound {
                component: name.as_str().to_owned(),
            }),
            Err(error) => Err(named(classify(&above, &leaf, &error), name.as_str())),
        }
    }

    /// Returns whether a descendant's name is taken by anything at all.
    ///
    /// A directory, a link and a device all count as taken. A storage failure is reported rather
    /// than read as an absence, because a caller that treated it as one would overwrite something
    /// it could not see.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the platform would not answer.
    pub fn occupied(&self, name: &RelativeName) -> Result<bool, Escape> {
        match self.probe(name) {
            Ok(_) => Ok(true),
            Err(Escape::NotFound { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Renames a descendant of this directory into a descendant of `destination`, replacing what
    /// is there.
    ///
    /// Both names have every prefix resolved against their own authorised directory first, so
    /// neither side can be redirected by a link, and the rename itself is one operation relative
    /// to the two authorised handles.
    ///
    /// On Windows the rename is tried again while another program holds the file it renames or
    /// the one it replaces, as [`kr_flush::retry_while_held`] says; elsewhere it is made once.
    /// `unchanged` is the caller's own check of what the rename stands on, run before every
    /// attempt, since what it looked at can change while the rename waits. One that breaks ends the
    /// rename with nothing renamed, and what it broke with is the answer.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::WrongEnvironment`] when the two handles belong to different environments,
    /// the first rule either name breaks, or the rename failure.
    pub fn rename_into<R>(
        &self,
        name: &RelativeName,
        destination: &Self,
        destination_name: &RelativeName,
        unchanged: impl FnMut() -> ControlFlow<R>,
    ) -> Result<ControlFlow<R>, Escape> {
        // Two environments are never one filesystem authority, even when they share a disk.
        destination.check_environment(self.environment_id)?;
        // Both names are one component, so the rename is a single operation relative to the two
        // authorised handles with nothing resolved above either. A multi-component name would put
        // two resolutions before the rename and a window between them, which is the one thing a
        // mutation across two directories must not have.
        single_component(name)?;
        single_component(destination_name)?;
        check_component(name.as_str())?;
        check_component(destination_name.as_str())?;
        attempted_while_unchanged(unchanged, || {
            self.directory.rename(
                name.as_str(),
                &destination.directory,
                destination_name.as_str(),
            )
        })
        .map_err(|error| Escape::Unopenable {
            component: destination_name.as_str().to_owned(),
            detail: error.to_string(),
        })
    }

    /// Gives a descendant of this directory a name in `destination` that must not exist: a first
    /// publication, which never replaces what is there.
    ///
    /// The one portable atomic no-replace publish. It fails when the destination name is taken, on
    /// every platform, so a file that appeared between a check and the publication is never
    /// overwritten. Both names are one component for the same reason a rename's are.
    ///
    /// On Windows it is a rename that does not replace, between the paths the two handles report,
    /// as every rename there is, and `name` no longer names the file once it succeeds; a directory
    /// is given its name the same way there. It is tried again while another program holds the
    /// file, or one inside the directory, as [`kr_flush::retry_while_held`] says. A link is not used
    /// there: a file given a name by a link can be held by the system, where a scanner reads it,
    /// for a minute and more, and a later rename over it or removal of it is refused all that time.
    /// Elsewhere it is a link relative to the two authorised handles, made once, which names a file
    /// and never a directory, and `name` names the file as well until the caller removes it.
    ///
    /// `unchanged` is the caller's own check of what the publication stands on, run before every
    /// attempt. One that breaks ends the publication with nothing given a name, and what it broke
    /// with is the answer.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::WrongEnvironment`] for two environments, the first rule either name
    /// breaks, or the publication's failure, which includes the destination already existing.
    pub fn publish_into<R>(
        &self,
        name: &RelativeName,
        destination: &Self,
        destination_name: &RelativeName,
        unchanged: impl FnMut() -> ControlFlow<R>,
    ) -> Result<ControlFlow<R>, Escape> {
        destination.check_environment(self.environment_id)?;
        single_component(name)?;
        single_component(destination_name)?;
        check_component(name.as_str())?;
        check_component(destination_name.as_str())?;
        attempted_while_unchanged(unchanged, || {
            self.name_without_replacing(name, destination, destination_name)
        })
        .map_err(|error| Escape::Unopenable {
            component: destination_name.as_str().to_owned(),
            detail: error.to_string(),
        })
    }

    /// Gives `name`'s file the name `destination_name` in `destination` unless that is taken: a
    /// link relative to the two handles.
    #[cfg(not(windows))]
    fn name_without_replacing(
        &self,
        name: &RelativeName,
        destination: &Self,
        destination_name: &RelativeName,
    ) -> std::io::Result<()> {
        self.directory.hard_link(
            name.as_str(),
            &destination.directory,
            destination_name.as_str(),
        )
    }

    /// Gives `name`'s file the name `destination_name` in `destination` unless that is taken: a
    /// rename that does not replace, between the paths the two handles report.
    #[cfg(windows)]
    fn name_without_replacing(
        &self,
        name: &RelativeName,
        destination: &Self,
        destination_name: &RelativeName,
    ) -> std::io::Result<()> {
        use std::os::windows::io::AsHandle as _;

        let from = crate::windows::final_path(self.directory.as_handle())?.join(name.as_str());
        let to = crate::windows::final_path(destination.directory.as_handle())?
            .join(destination_name.as_str());
        kr_flush::publish_without_replacing(&from, &to)
    }

    /// Removes a descendant, whether it is a file or a link.
    ///
    /// # Errors
    ///
    /// Returns the first rule the name breaks, or the removal failure. A name that is already
    /// absent succeeds.
    pub fn remove(&self, name: &RelativeName) -> Result<(), Escape> {
        // One component, as for every other operation that changes what a directory holds.
        single_component(name)?;
        match self.directory.remove_file_or_symlink(name.as_str()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Escape::Unopenable {
                component: name.as_str().to_owned(),
                detail: error.to_string(),
            }),
        }
    }

    /// Removes `name` from this directory, and everything beneath it, through `opened`.
    ///
    /// `opened` is the handle this authority gave for `name`, and the caller has checked it: its
    /// identity, and whatever else the caller's own rule asks of it. The removal goes through that
    /// handle and through handles it opens itself, never through a path, so what the check
    /// established is true of the tree that goes.
    ///
    /// * **The name has to hold `opened` when the removal starts**, or nothing is removed. A mount
    ///   put on the name since the caller opened the tree is refused as any other replacement is,
    ///   and the look at the name goes into a mount only where the caller handed over the root of
    ///   one (the opened directory is on another mount than the one that holds the name). Where
    ///   the next bullet says the look cannot be kept out of a mount, this one cannot either.
    /// * **Each directory beneath is entered the way a descent enters one**: opened without
    ///   following a link, as a directory, against the handle above it, and kept open until
    ///   everything in it is gone. The removal stays on the mount `opened` is on, whether or not
    ///   this authority was confined to one, so a directory mounted into the tree is refused before
    ///   anything in it is reached: a recursive removal that crossed into another filesystem would
    ///   take away what no name inside the tree named. On Linux from 5.6, which has `openat2`,
    ///   nothing is asked of the other filesystem either, not even a look at its root, so a mount
    ///   whose server does not answer stops the removal as any other mount does instead of holding
    ///   it. On an older kernel, in a sandbox that refuses the call, and elsewhere, the mount is
    ///   found by looking at the entry and opening it and comparing its mount, and a mount that
    ///   never answers holds the removal at that look.
    /// * **Nothing is followed.** On Unix an entry that is not a directory is unlinked by its name
    ///   in the handle of the directory it is in, which removes a link as a link and cannot remove a
    ///   directory, so an entry replaced by a directory in the meantime stops the removal rather
    ///   than being emptied. On Windows a file goes through its own handle instead, so a
    ///   replacement at its name is never what goes. A link and an emptied directory there are
    ///   removed by name, and the name is resolved from the path the held directory's handle
    ///   reports, which is a removal by path: the platform removes a directory in no other way.
    /// * **A directory's name goes only once the directory is empty, and only while the name still
    ///   holds the directory this removal emptied.** A replacement at the old name stops the
    ///   removal and is never emptied, and an empty-directory removal refuses anything put into the
    ///   directory after it was emptied.
    /// * **Ok means every directory this removal emptied is gone.** Once a directory's name has
    ///   been removed, the directory is asked, through the handle the removal still holds, whether
    ///   it went with the name, and one still there under another name stops the removal. The
    ///   removal of a name is not the removal of the directory checked there when something else
    ///   happened at the name in between, and a platform can answer it as done even then: Apple's
    ///   filesystem does when a rename takes the directory elsewhere at the same moment. On
    ///   Windows this is weaker, as the last paragraph says. On APFS, HFS+ and FAT volumes a
    ///   removed directory lists nothing, so what the directory lists is the whole answer and no
    ///   rename can change it. A volume whose driver goes on listing a removed directory, exFAT for
    ///   one, cannot be asked that way: there the answer rests on where the handle says the
    ///   directory is, read twice around a look at what is at that path. That catches a directory
    ///   moved once. It is beaten by one moved away and back between the two reads, which it takes
    ///   for a directory that was never moved, and by a network volume whose reported path does
    ///   not follow a rename made by another client. On every Unix volume, a directory that lists
    ///   no entry, not even `.` and `..`, is taken as gone, which is false of a filesystem that
    ///   leaves them out for a directory that exists.
    /// * **A refusal is never retried as a removal with fewer checks.** A depth past
    ///   [`MAX_REMOVAL_DEPTH`], a directory met twice on the way down and every failure each stop
    ///   the removal.
    ///
    /// A removal that stops has removed what it removed. Nothing is put back, and the refusal names
    /// where it stopped and how many entries went before it did.
    ///
    /// What this cannot promise is stated rather than implied: between the moment a name is checked
    /// and the moment it is removed, whoever may write in the directory that holds it can put
    /// something else there, which then goes in its place: a file at a file's name, or an empty
    /// directory at an emptied one's. That is a process running as this same account, or an
    /// account the directory's mode or access list admits, and each of them could already remove
    /// what it put there. A caller that needs that to be this account alone asks, through the
    /// handle, that `opened` is a directory only this account can change
    /// ([`Privacy::Exclusive`]); nothing beneath such a directory is reachable by anyone else.
    /// When a directory goes in the place of one this removal emptied, the removal says so, as
    /// above, and does not answer Ok. On Windows the handle has to be let go before the name can
    /// be removed, so nothing is left to ask afterwards: there Ok means that the name went, and
    /// that it held the directory this removal emptied until the handle was let go.
    ///
    /// # Errors
    ///
    /// Returns the first rule `name` breaks, [`Escape::WrongEnvironment`] for a handle of another
    /// environment, [`Escape::IdentityChanged`] when the name does not hold `opened` and nothing
    /// was removed, [`Escape::CrossedMount`] or [`Escape::Unopenable`] when the mount rule cannot
    /// be established and nothing was removed, and [`Escape::RemovalStopped`] naming where the
    /// removal stopped once it had begun, a directory still there after its name went included.
    pub fn remove_tree(&self, name: &RelativeName, opened: Self) -> Result<(), Escape> {
        // One component, as for every other operation that changes what a directory holds.
        single_component(name)?;
        check_component(name.as_str())?;
        opened.check_environment(self.environment_id)?;
        let entry = OsStr::new(name.as_str());
        // The mount rule travels with the removal whoever asked for it. An authority that carries
        // it already compares `opened` with its own mount; one that does not starts the removal on
        // the mount `opened` itself is on.
        let opened = self.confine_like_me(opened, name.as_str())?;
        let opened = if opened.mount.is_some() {
            opened
        } else {
            opened.confined_to_one_mount()?
        };
        // A name that holds the root of a mount, which a caller can hand over where this authority
        // has no mount rule of its own, is followed into at its end: the directory the caller
        // checked is on the mount, and the name leads there. A name on the mount that holds it is
        // not, so a mount put on it afterwards is refused without a look into it. This is decided
        // from the handles alone, before the name is looked at, because the look is the first
        // request this removal makes of whatever is at the name.
        let held_on = match self.mount {
            Some(mount) => mount,
            None => mount_of(&self.directory, &self.display.display().to_string())?,
        };
        let name_leads_into_a_mount = opened.mount != Some(held_on);
        // The object the caller checked, or nothing: a different object at the name is not what
        // the caller asked to take away.
        same_object_at(
            &self.directory,
            entry,
            opened.identity,
            name.as_str(),
            name_leads_into_a_mount,
        )?;
        let mut removal = Removal {
            name: name.as_str().to_owned(),
            removed: 0,
            held: vec![opened.identity],
        };
        removal.empty(&opened, name.as_str())?;
        removal.take_directory(self, entry, opened, name.as_str(), name_leads_into_a_mount)
    }

    /// Opens one entry a listing of this directory returned, as a directory of its own.
    ///
    /// The entry is a name the directory holds rather than one a caller supplied, so it is not
    /// parsed as a relative name: a tree holds names a relative name refuses, such as a Windows
    /// device name on a Unix host, and every one of them has to be removable. It is opened the way
    /// each step of a descent is: without following a link, as a directory, and on this
    /// authority's mount where the authority is confined to one. On Linux from 5.6, which has
    /// `openat2`, the open itself refuses to go into a mount, so a mount whose server does not
    /// answer is refused without being asked anything.
    fn enter(&self, entry: &OsStr, reported: &str) -> Result<Self, Escape> {
        let opened = open_in_place(&self.directory, entry, reported)?;
        refuse_reparse_point(&opened, reported)?;
        let mut display = self.display.clone();
        display.push(entry);
        let child = Self::from_handle(self.environment_id, opened, display)?;
        self.confine_like_me(child, reported)
    }

    /// Flushes this directory's own entries to storage.
    ///
    /// A payload file that is created, or renamed into the completed area, is not durable until
    /// the directory that names it is. The journal commits after this, so a record that says a
    /// file exists is never more durable than the name. The directory is flushed through a second
    /// handle opened from the one held, never through its name, and `kind` is the name that was
    /// created, renamed or removed in it, a file's or a directory's, which is the right that
    /// handle asks for on Windows.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::Unopenable`] when the flush fails.
    pub fn sync(&self, kind: NameKind) -> Result<(), Escape> {
        flush_held_directory(&self.directory, kind).map_err(|error| Escape::Unopenable {
            component: self.display.display().to_string(),
            detail: error.to_string(),
        })
    }

    /// Returns the host path of a descendant, for a grant that has to name one.
    ///
    /// This is the one place a path leaves the authority, and it is never how the host itself
    /// reaches a file: it is what a narrow read grant hands to an agent that must open the file
    /// with its own tools.
    #[must_use]
    pub fn host_path(&self, name: &RelativeName) -> PathBuf {
        let mut path = self.display.clone();
        for component in name.components() {
            path.push(component);
        }
        path
    }

    /// Opens every component above the last one, keeping each handle as the next one's parent.
    ///
    /// This is the whole of how a name is resolved here. Each step is opened with the no-follow
    /// open against the handle above it, checked where the authority has something to check, and
    /// then held: the directory that comes back is the directory the next component is opened in,
    /// and for the last component it is the directory the caller's object is opened in. Nothing
    /// resolves the name again afterwards, so nothing that was checked can be replaced by
    /// something that was not between the check and the open.
    ///
    /// What comes back is that last directory and the final component, unopened.
    fn descend(&self, name: &RelativeName) -> Result<(Dir, String), Escape> {
        let components = name.components();
        let Some((leaf, above)) = components.split_last() else {
            return Err(Escape::Empty);
        };
        check_component(leaf)?;
        let mut here = self
            .directory
            .try_clone()
            .map_err(|error| Escape::Unopenable {
                component: self.display.display().to_string(),
                detail: error.to_string(),
            })?;
        let mut walked = String::new();
        for component in above {
            check_component(component)?;
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(component);
            let step = open_step(&here, component, &walked)?;
            // And, where the caller asked for it, on the mount this authority is confined to. A
            // directory mounted over a name inside the tree holds content the name never named,
            // reached by a path that crosses no link, so a name that descends through one does
            // not resolve at all.
            if let Some(mount) = self.mount
                && mount_of(&step, &walked)? != mount
            {
                return Err(Escape::CrossedMount { component: walked });
            }
            here = step;
        }
        Ok((here, (*leaf).to_owned()))
    }

    /// Gives an authority this one hands out the same mount rule, and refuses one somewhere else.
    fn confine_like_me(&self, child: Self, what: &str) -> Result<Self, Escape> {
        let Some(mount) = self.mount else {
            return Ok(child);
        };
        let child = child.confined_to_one_mount()?;
        if child.mount == Some(mount) {
            Ok(child)
        } else {
            Err(Escape::CrossedMount {
                component: what.to_owned(),
            })
        }
    }
}

/// One recursive removal on its way through a tree.
struct Removal {
    /// The entry the removal was asked to take away, for the refusal.
    name: String,
    /// How many entries have gone so far.
    removed: u64,
    /// The identity of every directory held open on the way down, the first one included. A
    /// directory met again is a loop in the tree, and the removal stops rather than going round it.
    held: Vec<ObjectIdentity>,
}

impl Removal {
    /// Turns a refusal met part way into the removal's own, naming where it stopped.
    fn stopped(&self, at: &str, reason: Escape) -> Escape {
        Escape::RemovalStopped {
            name: self.name.clone(),
            stopped_at: at.to_owned(),
            removed: self.removed,
            reason: Box::new(reason),
        }
    }

    /// Removes everything in one directory this removal holds, through that directory's handle.
    fn empty(&mut self, directory: &AuthorisedDirectory, at: &str) -> Result<(), Escape> {
        // Every name is read before anything is removed, and the listing is closed by then: one
        // directory is not listed and changed at once.
        let entries =
            entry_names(&directory.directory, at).map_err(|reason| self.stopped(at, reason))?;
        for entry in entries {
            let here = format!("{at}/{}", entry.to_string_lossy());
            // Asked of the name without following it, and without going into a mount where the
            // platform can say so. Only a directory is descended into, and whether it is one is
            // settled by the open that enters it; everything else is removed by a call that
            // cannot remove a directory, whatever this said.
            match look_at(&directory.directory, &entry, false) {
                Ok(Looked::Object {
                    is_directory: true, ..
                }) => self.descend(directory, &entry, &here)?,
                Ok(Looked::Object { .. }) => {
                    remove_non_directory(&directory.directory, &entry)
                        .map_err(|error| self.stopped(&here, entry_failure(&here, &error)))?;
                    self.removed += 1;
                }
                // A mount is not this tree's to take, and it is refused here as it is where a
                // directory is entered, without a look at what is on the other side of it.
                Ok(Looked::Mount) => {
                    return Err(self.stopped(
                        &here,
                        Escape::CrossedMount {
                            component: here.clone(),
                        },
                    ));
                }
                // Gone since the listing, whoever took it: nothing of it is left to remove.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(self.stopped(&here, entry_failure(&here, &error))),
            }
        }
        Ok(())
    }

    /// Enters one directory, empties it through the handle it entered, and takes its name away.
    fn descend(
        &mut self,
        directory: &AuthorisedDirectory,
        entry: &OsStr,
        here: &str,
    ) -> Result<(), Escape> {
        if self.held.len() >= MAX_REMOVAL_DEPTH {
            return Err(self.stopped(
                here,
                Escape::TooLong {
                    detail: format!(
                        "{here} is more than {MAX_REMOVAL_DEPTH} directories deep, and a removal \
                         goes no deeper"
                    ),
                },
            ));
        }
        let child = directory
            .enter(entry, here)
            .map_err(|reason| self.stopped(here, reason))?;
        if self.held.contains(&child.identity) {
            return Err(self.stopped(
                here,
                Escape::WrongKind {
                    detail: format!(
                        "{here} is a directory this removal is already inside, so the tree loops"
                    ),
                },
            ));
        }
        self.held.push(child.identity);
        self.empty(&child, here)?;
        self.held.pop();
        self.take_directory(directory, entry, child, here, false)
    }

    /// Takes away the name of a directory this removal has emptied.
    ///
    /// `across_mounts` is set for the directory the removal was asked to take away when it is the
    /// root of a mount, which the caller may have handed over, and not for a directory beneath it
    /// or one on the mount that holds it: a mount put on those names is not something this
    /// removal looks into.
    fn take_directory(
        &mut self,
        holder: &AuthorisedDirectory,
        entry: &OsStr,
        emptied: AuthorisedDirectory,
        here: &str,
        across_mounts: bool,
    ) -> Result<(), Escape> {
        remove_empty(&holder.directory, entry, emptied, here, across_mounts)
            .map_err(|reason| self.stopped(here, reason))?;
        self.removed += 1;
        Ok(())
    }
}

/// Takes away the name of a directory `holder` holds, which the caller holds open as `emptied`.
///
/// Only while the name still holds that directory, and only while it is empty. A replacement at
/// the name is refused rather than emptied, and an empty-directory removal refuses a directory
/// anything was put into, so what somebody else put there stays. This is the one place a
/// directory goes by name, and it goes only as the directory that was checked. Where the handle
/// can be held across the removal of the name, the directory is then asked whether it went with
/// the name, and one that did not is refused rather than reported gone.
///
/// A name with a mount on it holds the mount's root and not the directory, and where the platform
/// can say so without going into the mount the check refuses it, unless `across_mounts` is set.
fn remove_empty(
    holder: &Dir,
    entry: &OsStr,
    emptied: AuthorisedDirectory,
    reported: &str,
    across_mounts: bool,
) -> Result<(), Escape> {
    #[cfg(feature = "testing")]
    testing::reached(testing::RemovalStep::Emptied, reported);
    same_object_at(holder, entry, emptied.identity, reported, across_mounts)?;
    // Windows removes a directory only by its name and only once no handle on it is open, because
    // the handles this host resolves names through are opened so that nothing can rename or
    // delete a directory beneath them. Unix does not mind, so there the handle stays open across
    // the removal, and is what shows afterwards whether the directory went with its name.
    #[cfg(windows)]
    drop(emptied);
    #[cfg(feature = "testing")]
    testing::reached(testing::RemovalStep::Checked, reported);
    remove_empty_directory(holder, entry).map_err(|error| entry_failure(reported, &error))?;
    #[cfg(feature = "testing")]
    testing::reached(testing::RemovalStep::Removed, reported);
    #[cfg(unix)]
    gone(&emptied, reported)?;
    Ok(())
}

/// Establishes, through the handle the removal still holds, that a directory whose name it has
/// just removed went with the name.
///
/// That the name went does not by itself mean the directory checked there did. A directory put at
/// the name between the check and the removal goes in its place, and Apple's filesystem answers a
/// removal of the name as done when a rename takes the directory to another name at the same
/// moment, which leaves it there with nothing removed at all. So the directory itself is asked, by
/// entering it again from the handle and listing it. A directory whose last name is gone cannot be
/// entered, or cannot be listed, on Linux, and on Apple platforms lists no entry, not even its own
/// `.` and `..`; every one of those is taken as gone. One that is still named somewhere can be
/// entered and lists at least those two.
///
/// On APFS, HFS+ and FAT volumes that is the whole answer: a removed directory lists nothing, so
/// one that lists something is one that is still named, and no rename can turn the one into the
/// other. It also takes a live directory that lists no entry, not even `.` and `..`, as gone,
/// which a filesystem that does not list them for a directory that exists would make a false
/// answer; none of those named here is one.
///
/// A filesystem that goes on listing a removed directory's own entries, as the exFAT driver on
/// Apple platforms does, cannot tell the two apart that way. There the directory counts as still
/// there if the path its handle reports holds it, or if the handle reports another path a moment
/// later, which is a directory that was moved meanwhile. That is evidence and not proof: a
/// directory moved away and back between the two reads looks like one that was never moved.
#[cfg(unix)]
fn gone(emptied: &AuthorisedDirectory, reported: &str) -> Result<(), Escape> {
    let unknown = |error: std::io::Error| Escape::Unopenable {
        component: reported.to_owned(),
        detail: format!(
            "its name was removed, and whether the directory this removal emptied went with it \
             could not be established: {error}"
        ),
    };
    // Entered again from the handle, which may be one that lists nothing itself, and listed from
    // the start.
    let entered = match rustix::fs::openat(
        &emptied.directory,
        ".",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) {
        Ok(entered) => entered,
        // The directory has no name left, so there is nothing to enter.
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::STALE) => return Ok(()),
        Err(error) => return Err(unknown(error.into())),
    };
    let mut listing = rustix::fs::Dir::new(entered).map_err(|error| unknown(error.into()))?;
    match listing.read() {
        None | Some(Err(rustix::io::Errno::NOENT | rustix::io::Errno::STALE)) => return Ok(()),
        Some(Err(error)) => return Err(unknown(error.into())),
        Some(Ok(_)) => {}
    }
    #[cfg(target_os = "macos")]
    if !listing_decides(&emptied.directory).map_err(unknown)?
        && !at_its_reported_path(emptied, reported).map_err(unknown)?
    {
        return Ok(());
    }
    Err(Escape::IdentityChanged {
        detail: format!(
            "{reported} was the directory {}, which this removal emptied; its name was removed, \
             and that directory is still there under another name",
            emptied.identity
        ),
    })
}

/// Whether the volume a directory is on lists nothing for a directory that has been removed, so
/// that a listing with an entry in it is the answer that the directory is still named.
///
/// APFS, HFS+ and FAT volumes do; a volume whose driver keeps listing a removed directory, or one
/// this has no reading for, does not, and is asked by where its handle says the directory is.
#[cfg(target_os = "macos")]
fn listing_decides(directory: &Dir) -> std::io::Result<bool> {
    let volume = rustix::fs::fstatfs(directory)?;
    let name: Vec<u8> = volume
        .f_fstypename
        .iter()
        .take_while(|character| **character != 0)
        .map(|character| character.cast_unsigned())
        .collect();
    Ok(matches!(name.as_slice(), b"apfs" | b"hfs" | b"msdos"))
}

/// Whether the directory an open handle holds is still named: the path the handle reports holds
/// it, or the handle reports another path once that has been looked at, which is a directory that
/// moved in between. A handle that reports no path the second time is a directory that has been
/// removed by someone else meanwhile, and that is gone.
///
/// Evidence, and nothing more: each path is looked at without following a link at its end, and
/// nothing is opened or changed through it.
#[cfg(target_os = "macos")]
fn at_its_reported_path(directory: &AuthorisedDirectory, reported: &str) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt as _;

    let reads = |directory: &AuthorisedDirectory| match rustix::fs::getpath(&directory.directory) {
        Ok(path) => Ok(Some(path)),
        // A directory with no path left is at none.
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(std::io::Error::from(error)),
    };
    let Some(first) = reads(directory)? else {
        return Ok(false);
    };
    #[cfg(feature = "testing")]
    testing::reached(testing::RemovalStep::Located, reported);
    #[cfg(not(feature = "testing"))]
    let _ = reported;
    let holds = match std::fs::symlink_metadata(OsStr::from_bytes(first.as_bytes())) {
        Ok(metadata) => {
            metadata.is_dir()
                && ObjectIdentity {
                    device: metadata.dev(),
                    file_id: metadata.ino(),
                } == directory.identity
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if holds {
        return Ok(true);
    }
    // A path that held nothing of the directory's may be one it left in between, which the path
    // it reports now shows, and a directory with no path now is one that is gone.
    Ok(reads(directory)?.is_some_and(|second| second.as_c_str() != first.as_c_str()))
}

/// Reads every name one directory holds, closing the listing before returning.
fn entry_names(directory: &Dir, at: &str) -> Result<Vec<OsString>, Escape> {
    let unreadable = |error: std::io::Error| Escape::Unopenable {
        component: at.to_owned(),
        detail: error.to_string(),
    };
    directory
        .entries()
        .map_err(unreadable)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(unreadable)
}

/// Checks that a name in `directory` holds the directory whose identity is `expected`.
///
/// A name that has a mount on it holds the mount's root and not the directory, whatever the
/// identities are; where the platform can say so, the look does not go into the mount to find out,
/// unless `across_mounts` is set, which a caller that has been handed a mount's root asks for.
fn same_object_at(
    directory: &Dir,
    entry: &OsStr,
    expected: ObjectIdentity,
    reported: &str,
    across_mounts: bool,
) -> Result<(), Escape> {
    match look_at(directory, entry, across_mounts) {
        Ok(Looked::Object {
            is_directory,
            identity: found,
        }) => {
            if is_directory && found == expected {
                Ok(())
            } else {
                Err(Escape::IdentityChanged {
                    detail: format!(
                        "{reported} was the directory {expected}, and its name now holds {found}"
                    ),
                })
            }
        }
        Ok(Looked::Mount) => Err(Escape::IdentityChanged {
            detail: format!(
                "{reported} was the directory {expected}, and its name now holds a mount"
            ),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(Escape::IdentityChanged {
                detail: format!("{reported} was the directory {expected}, and its name is empty"),
            })
        }
        Err(error) => Err(entry_failure(reported, &error)),
    }
}

/// Reads a failure to reach or remove one entry of a tree as the refusal it is.
fn entry_failure(reported: &str, error: &std::io::Error) -> Escape {
    if is_link_errno(error) {
        return Escape::Link {
            component: reported.to_owned(),
        };
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        return Escape::NotFound {
            component: reported.to_owned(),
        };
    }
    Escape::Unopenable {
        component: reported.to_owned(),
        detail: error.to_string(),
    }
}

/// What one look at a name in a directory found.
enum Looked {
    /// An object, with what a removal needs to know of it before it does anything to it.
    Object {
        /// Whether it is a directory.
        is_directory: bool,
        /// Its identity.
        identity: ObjectIdentity,
    },
    /// A mount: the name leads to another filesystem, which a removal does not go into.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            dead_code,
            reason = "only Linux says a name is a mount without going into it"
        )
    )]
    Mount,
}

/// Looks at `entry` in `directory` without following a link and, on Linux, without going into a
/// mount, unless `across_mounts` is set.
///
/// On Linux the entry is opened as a path with the resolution barred from crossing a mount point,
/// which the kernel refuses before it asks the filesystem on the other side anything. A look at the
/// root of a mount whose server has gone does not return, and this one does. A kernel that does
/// not have the call, or that a sandbox will not let it use, looks at the entry the way every other
/// platform does, as does a platform that has no such call: there a mount that never answers holds
/// the removal at the look, and the mount rule is applied to what the entry opens as.
fn look_at(directory: &Dir, entry: &OsStr, across_mounts: bool) -> std::io::Result<Looked> {
    #[cfg(target_os = "linux")]
    if !across_mounts {
        match rustix::fs::openat2(
            directory,
            entry,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
            rustix::fs::ResolveFlags::NO_XDEV | rustix::fs::ResolveFlags::NO_MAGICLINKS,
        ) {
            Ok(found) => {
                let found = rustix::fs::fstat(&found)?;
                return Ok(Looked::Object {
                    is_directory: rustix::fs::FileType::from_raw_mode(found.st_mode)
                        == rustix::fs::FileType::Directory,
                    identity: ObjectIdentity {
                        device: found.st_dev,
                        file_id: found.st_ino,
                    },
                });
            }
            Err(rustix::io::Errno::XDEV) => return Ok(Looked::Mount),
            // The call is not there, or a sandbox answers a call it does not know with a refusal.
            Err(rustix::io::Errno::NOSYS | rustix::io::Errno::PERM) => {}
            Err(error) => return Err(error.into()),
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = across_mounts;
    let metadata = directory.symlink_metadata(entry)?;
    Ok(Looked::Object {
        is_directory: metadata.is_dir(),
        identity: ObjectIdentity {
            device: metadata.dev(),
            file_id: metadata.ino(),
        },
    })
}

/// Opens the directory `entry` names in `directory`, without following a link and, on Linux,
/// without going into a mount.
///
/// The refusal for a mount is [`Escape::CrossedMount`] at `reported`, the same one an authority
/// confined to one mount gives for a directory it opened and found on another.
fn open_in_place(directory: &Dir, entry: &OsStr, reported: &str) -> Result<Dir, Escape> {
    #[cfg(target_os = "linux")]
    match rustix::fs::openat2(
        directory,
        entry,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
        rustix::fs::ResolveFlags::NO_XDEV | rustix::fs::ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(opened) => return Ok(Dir::from_std_file(std::fs::File::from(opened))),
        Err(rustix::io::Errno::XDEV) => {
            return Err(Escape::CrossedMount {
                component: reported.to_owned(),
            });
        }
        Err(rustix::io::Errno::NOSYS | rustix::io::Errno::PERM) => {}
        Err(error) => return Err(entry_failure(reported, &error.into())),
    }
    directory
        .open_dir_nofollow(entry)
        .map_err(|error| entry_failure(reported, &error))
}

/// Removes one entry that is not a directory, relative to the handle of the directory it is in.
///
/// Without the flag that asks for a directory, the call cannot remove one, and it removes a link
/// rather than what the link names.
#[cfg(unix)]
fn remove_non_directory(directory: &Dir, entry: &OsStr) -> std::io::Result<()> {
    rustix::fs::unlinkat(directory, entry, rustix::fs::AtFlags::empty()).map_err(Into::into)
}

/// Removes one entry that is not a directory.
///
/// A file goes through its own handle, so nothing that happens to its name meanwhile has any
/// bearing on what goes. A link cannot be opened without being followed, so it is removed as a
/// link, by its name in the directory this removal holds; `cap-std` resolves that name from the
/// path the directory's handle reports, so this one is a removal by path. A directory refuses the
/// open as a file, and so stops the removal instead of being emptied.
#[cfg(windows)]
fn remove_non_directory(directory: &Dir, entry: &OsStr) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    match directory.open_with(entry, &options) {
        Ok(file) => crate::windows::dispose_of(&file),
        Err(error) if is_link_errno(&error) => directory.remove_file_or_symlink(entry),
        Err(error) => Err(error),
    }
}

/// Removes one empty directory, relative to the handle of the directory it is in.
#[cfg(unix)]
fn remove_empty_directory(directory: &Dir, entry: &OsStr) -> std::io::Result<()> {
    rustix::fs::unlinkat(directory, entry, rustix::fs::AtFlags::REMOVEDIR).map_err(Into::into)
}

/// Removes one empty directory by its name in the directory this removal holds.
///
/// `cap-std` resolves the name from the path the holder's handle reports, so on this platform this
/// is a removal by path; the platform has no removal of a directory through a handle this host can
/// hold, because the handles it resolves names through refuse to share deletion.
#[cfg(windows)]
fn remove_empty_directory(directory: &Dir, entry: &OsStr) -> std::io::Result<()> {
    directory.remove_dir(entry)
}

/// What this crate's own tests use to stand at each step at the end of a directory's removal,
/// where what somebody else does to the directory's name decides what the removal can report, and
/// what the tests of the crates that read a start directory's chain use to make one step of the
/// climb above it fail, or to make a step find something else than what it read.
///
/// Compiled only with this crate's `testing` feature, which the crate's own tests enable and the
/// product never turns on.
#[cfg(feature = "testing")]
pub mod testing {
    use std::cell::RefCell;

    use super::ObjectIdentity;

    /// A step at the end of removing one directory the removal has emptied.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RemovalStep {
        /// Everything in the directory is gone, and its name has not been looked at yet.
        Emptied,
        /// Its name was found to hold the directory, and has not been removed yet.
        Checked,
        /// Its name has been removed.
        Removed,
        /// On Apple platforms, where a removed directory's own path is being read to tell whether
        /// it survived: the path has been read and is about to be looked at.
        Located,
    }

    /// What a test does at a step: given the step and the directory, named as a removal's refusal
    /// names it (the tree's own name, or a path beneath it).
    type Hook = Box<dyn FnMut(RemovalStep, &str)>;

    std::thread_local! {
        /// The hook the test running on this thread set, if any.
        static AT_STEP: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Runs `hook` on this thread at each step at the end of every directory a removal on this
    /// thread takes away, until the returned guard is dropped. A removal runs on its caller's
    /// thread, so a test's hook sees only its own removals.
    #[must_use = "the hook is removed when the guard is dropped"]
    pub fn at_removal_step(hook: impl FnMut(RemovalStep, &str) + 'static) -> AtRemovalStep {
        AT_STEP.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        AtRemovalStep(())
    }

    /// Removes the hook [`at_removal_step`] set, when it is dropped.
    #[derive(Debug)]
    pub struct AtRemovalStep(());

    impl Drop for AtRemovalStep {
        fn drop(&mut self) {
            AT_STEP.with(|slot| *slot.borrow_mut() = None);
        }
    }

    /// Runs the hook the test on this thread set, if any. It is taken out while it runs, so a
    /// removal it makes itself does not run it again.
    pub(crate) fn reached(step: RemovalStep, directory: &str) {
        let taken = AT_STEP.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = taken {
            hook(step, directory);
            AT_STEP.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }

    std::thread_local! {
        /// Whether a test on this thread made the system's query for the default start folder
        /// fail.
        static DEFAULT_START_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// The system error the failed query reports.
    pub(super) const QUERY_ERROR: i32 = 1;

    /// Makes the system's query for the folder a session starts in when none is named fail on
    /// this thread, until the returned guard is dropped, as it does on a host that cannot say
    /// where its Windows directory is. A query runs on its caller's thread, so only this test's
    /// own asks fail.
    #[must_use = "the query works again when the guard is dropped"]
    pub fn fail_the_default_start_query() -> DefaultStartQueryFailure {
        DEFAULT_START_FAILS.with(|fails| fails.set(true));
        DefaultStartQueryFailure(())
    }

    /// Makes the query work again, when it is dropped.
    #[derive(Debug)]
    pub struct DefaultStartQueryFailure(());

    impl Drop for DefaultStartQueryFailure {
        fn drop(&mut self) {
            DEFAULT_START_FAILS.with(|fails| fails.set(false));
        }
    }

    /// Whether the query for the default start folder is to fail on this thread.
    pub(super) fn default_start_query_fails() -> bool {
        false
    }

    /// The steps of a climb that tests have armed to fail, each as the identity of the directory
    /// the climb began at and the number of the step.
    static CLIMB_FAILURES: std::sync::Mutex<Vec<(ObjectIdentity, usize)>> =
        std::sync::Mutex::new(Vec::new());

    /// How many steps the climbs that began at each directory have made, by its identity.
    static CLIMB_STEPS: std::sync::Mutex<Vec<(ObjectIdentity, usize)>> =
        std::sync::Mutex::new(Vec::new());

    /// Takes a lock whose holder panicked: what these tables hold is still what it was.
    fn locked<T>(table: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Makes step number `step` of the climb that begins at the directory with identity `start`
    /// fail, once, until the returned guard is dropped. Step 0 is the one from the directory to
    /// its parent. Every permission stays as it was, so what a name would still give can be shown.
    ///
    /// The failure is keyed by the identity of the directory the climb began at and not by the
    /// thread, because a climb may run on a thread of its own: a climb of any other directory, on
    /// any thread, sees nothing of it.
    #[must_use = "the failure is disarmed when the guard is dropped"]
    pub fn fail_a_climb_step(start: ObjectIdentity, step: usize) -> ClimbStepFailure {
        locked(&CLIMB_FAILURES).push((start, step));
        ClimbStepFailure { start, step }
    }

    /// Disarms the failure [`fail_a_climb_step`] armed, when it is dropped.
    #[derive(Debug)]
    pub struct ClimbStepFailure {
        start: ObjectIdentity,
        step: usize,
    }

    impl Drop for ClimbStepFailure {
        fn drop(&mut self) {
            let armed = (self.start, self.step);
            locked(&CLIMB_FAILURES).retain(|entry| *entry != armed);
        }
    }

    /// Returns how many steps the climbs that began at the directory with identity `start` have
    /// made in this process, the one that failed included.
    #[must_use]
    pub fn climb_steps_made(start: ObjectIdentity) -> usize {
        locked(&CLIMB_STEPS)
            .iter()
            .find(|(counted, _)| *counted == start)
            .map_or(0, |(_, made)| *made)
    }

    /// Counts the step about to be made and says whether it is the one armed to fail, which is
    /// then disarmed.
    pub(super) fn before_a_climb_step(start: ObjectIdentity, step: usize) -> bool {
        {
            let mut steps = locked(&CLIMB_STEPS);
            match steps.iter_mut().find(|(counted, _)| *counted == start) {
                Some((_, made)) => *made += 1,
                None => steps.push((start, 1)),
            }
        }
        let mut armed = locked(&CLIMB_FAILURES);
        armed
            .iter()
            .position(|entry| *entry == (start, step))
            .is_some_and(|index| {
                armed.remove(index);
                true
            })
    }

    /// What a step of a climb is made to find in place of what it found, after it made the real
    /// open or the real read.
    #[cfg(unix)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Replaced {
        /// The identity of the parent, read as this one.
        ParentIdentity(ObjectIdentity),
        /// The answer of the mount reader, replaced by its own refusal of a host that does not
        /// report which mount a directory was resolved through.
        #[cfg(target_os = "linux")]
        MountRefused,
        /// The open of `/`, replaced by a failure of the kind a process at its limit of open files
        /// gets.
        RootOpenFailed,
    }

    /// The replacements tests have armed, each with the identity of the directory a step is made
    /// from: a step from any other directory sees nothing of them.
    #[cfg(unix)]
    static REPLACEMENTS: std::sync::Mutex<Vec<(ObjectIdentity, Replaced)>> =
        std::sync::Mutex::new(Vec::new());

    /// Arms a replacement for the steps made from `directory`.
    #[cfg(unix)]
    fn arm(directory: ObjectIdentity, kind: Replaced) -> Replacement {
        locked(&REPLACEMENTS).push((directory, kind));
        Replacement { directory, kind }
    }

    /// Makes every step that reads the parent of the directory with identity `directory` read the
    /// parent's identity as `read`, until the returned guard is dropped. The step still opens the
    /// parent and reads its identity for real, and then takes `read` in its place.
    #[cfg(unix)]
    #[must_use = "the replacement is removed when the guard is dropped"]
    pub fn read_the_parent_of_as(directory: ObjectIdentity, read: ObjectIdentity) -> Replacement {
        arm(directory, Replaced::ParentIdentity(read))
    }

    /// Makes every mount read of a step made from the directory with identity `directory` end in
    /// the mount reader's own refusal, as on a host that reports no mount, until the returned
    /// guard is dropped. The step still asks the kernel for the mount first.
    #[cfg(target_os = "linux")]
    #[must_use = "the replacement is removed when the guard is dropped"]
    pub fn refuse_the_mount_read_at(directory: ObjectIdentity) -> Replacement {
        arm(directory, Replaced::MountRefused)
    }

    /// Makes the open of `/` that a step made from the directory with identity `directory` makes
    /// fail, as at the limit of open files, until the returned guard is dropped. The step still
    /// opens `/` for real first.
    #[cfg(unix)]
    #[must_use = "the replacement is removed when the guard is dropped"]
    pub fn fail_the_open_of_the_root_at(directory: ObjectIdentity) -> Replacement {
        arm(directory, Replaced::RootOpenFailed)
    }

    /// Removes the replacement that armed it, when it is dropped.
    #[cfg(unix)]
    #[derive(Debug)]
    pub struct Replacement {
        directory: ObjectIdentity,
        kind: Replaced,
    }

    #[cfg(unix)]
    impl Drop for Replacement {
        fn drop(&mut self) {
            let armed = (self.directory, self.kind);
            locked(&REPLACEMENTS).retain(|entry| *entry != armed);
        }
    }

    /// Whether `kind` is armed for the steps made from `directory`.
    #[cfg(unix)]
    fn is_armed(directory: ObjectIdentity, kind: Replaced) -> bool {
        locked(&REPLACEMENTS).contains(&(directory, kind))
    }

    /// The identity a step made from `directory` read for its parent, or the one a test armed in
    /// its place.
    #[cfg(unix)]
    pub(super) fn parent_identity(
        directory: ObjectIdentity,
        read: ObjectIdentity,
    ) -> ObjectIdentity {
        locked(&REPLACEMENTS)
            .iter()
            .find_map(|(armed, kind)| match kind {
                Replaced::ParentIdentity(replacement) if *armed == directory => Some(*replacement),
                _ => None,
            })
            .unwrap_or(read)
    }

    /// The mount a step made from `directory` read, or the reader's refusal where a test armed it.
    #[cfg(target_os = "linux")]
    pub(super) fn mount_read(
        directory: ObjectIdentity,
        read: Result<super::MountId, super::Escape>,
    ) -> Result<super::MountId, super::Escape> {
        if is_armed(directory, Replaced::MountRefused) {
            return super::mount_reported(0, 0, 0, "a directory of the climb");
        }
        read
    }

    /// The result of the open of `/` that a step made from `directory` made, or a failure where a
    /// test armed it.
    #[cfg(unix)]
    pub(super) fn root_opened(
        directory: ObjectIdentity,
        opened: rustix::io::Result<std::os::fd::OwnedFd>,
    ) -> rustix::io::Result<std::os::fd::OwnedFd> {
        if is_armed(directory, Replaced::RootOpenFailed) {
            return Err(rustix::io::Errno::MFILE);
        }
        opened
    }
}

/// An opened object beneath an authorised directory.
#[derive(Debug)]
pub struct AuthorisedFile {
    environment_id: EnvironmentId,
    file: File,
    identity: ObjectIdentity,
    byte_len: u64,
    policy: ObjectPolicy,
}

impl AuthorisedFile {
    fn adopt(
        environment_id: EnvironmentId,
        file: File,
        what: &str,
        policy: ObjectPolicy,
    ) -> Result<Self, Escape> {
        // The metadata comes from the open handle, not from the name: what was opened is what is
        // checked, so a name replaced between the open and the check decides nothing.
        let metadata = file.metadata().map_err(|error| Escape::Unopenable {
            component: what.to_owned(),
            detail: error.to_string(),
        })?;
        policy.check(&metadata, what)?;
        Ok(Self {
            environment_id,
            identity: ObjectIdentity {
                device: metadata.dev(),
                file_id: metadata.ino(),
            },
            byte_len: metadata.len(),
            file,
            policy,
        })
    }

    /// Returns the environment this handle belongs to.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Returns the identity read through the handle when it was opened.
    #[must_use]
    pub const fn identity(&self) -> ObjectIdentity {
        self.identity
    }

    /// Returns the length read through the handle when it was opened.
    #[must_use]
    pub const fn byte_len(&self) -> u64 {
        self.byte_len
    }

    /// Returns the underlying handle.
    #[must_use]
    pub const fn handle(&self) -> &File {
        &self.file
    }

    /// Returns the underlying handle for writing.
    pub const fn handle_mut(&mut self) -> &mut File {
        &mut self.file
    }

    /// Consumes the wrapper and returns the handle.
    #[must_use]
    pub fn into_handle(self) -> File {
        self.file
    }

    /// Returns true when this file carries protection beyond its mode bits.
    ///
    /// Asked of **this handle**, never of a name: a name asked twice can be two different files,
    /// and what a caller decides from this is whether replacing the file would take protection
    /// away from it or give protection to it.
    ///
    /// Each platform keeps its list somewhere else and this asks each in its own way. A POSIX list
    /// includes the mode bits themselves, and the kernel writes its extended attribute only when
    /// there is something a mode cannot say; an Apple list lives beside the mode bits, reachable
    /// only through the platform's own interface. A platform this host does not know how to ask
    /// answers false, which is the answer that leaves a caller carrying the mode bits alone.
    #[must_use]
    pub fn carries_access_control(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsFd as _;

            crate::apple::carries_access_control(self.file.as_fd())
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsFd as _;

            match rustix::fs::fgetxattr_query(self.file.as_fd(), "system.posix_acl_access") {
                // There is one, and this asked for its length rather than reading it.
                Ok(_) | Err(rustix::io::Errno::RANGE) => true,
                // No such attribute, or a filesystem that keeps none.
                Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => false,
                // A file this host could not ask about is one whose protection it cannot say it
                // can carry across.
                Err(_) => true,
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            crate::windows::carries_access_control(self.file.as_handle())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            // A platform this host does not know how to ask. It answers false, which leaves a
            // caller carrying the mode bits alone, and that is what the callers state as a limit
            // rather than something this establishes.
            false
        }
    }

    /// Returns the access-control list of this file.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform call fails for a reason other than absence.
    pub fn access_control(&self) -> std::io::Result<AccessControl> {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsFd as _;

            match crate::apple::read_access_control(self.file.as_fd())? {
                Some(acl) => Ok(AccessControl::Apple(acl)),
                None => Ok(AccessControl::None),
            }
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsFd as _;

            match read_linux_access_control(self.file.as_fd())? {
                Some(bytes) => Ok(AccessControl::Posix(bytes)),
                None => Ok(AccessControl::None),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            // The whole list, the object's own entries and its inherited ones alike: what an
            // object inherits is not protection a replacement carries, but a reading that dropped
            // it would not be a reading of what is there.
            Ok(AccessControl::Windows(crate::windows::read_access_control(
                self.file.as_handle(),
            )?))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            Ok(AccessControl::Unsupported)
        }
    }

    /// Sets or clears the access-control list of this file.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform call fails.
    pub fn set_access_control(&self, acl: &AccessControl) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsFd as _;

            match acl {
                AccessControl::None => crate::apple::set_access_control(self.file.as_fd(), None),
                AccessControl::Apple(apple_acl) => {
                    crate::apple::set_access_control(self.file.as_fd(), Some(apple_acl))
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsFd as _;

            match acl {
                AccessControl::None => set_linux_access_control(self.file.as_fd(), None),
                AccessControl::Posix(bytes) => {
                    set_linux_access_control(self.file.as_fd(), Some(bytes))
                }
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            match acl {
                AccessControl::None => {
                    crate::windows::set_access_control(self.file.as_handle(), None)
                }
                AccessControl::Windows(list) => {
                    crate::windows::set_access_control(self.file.as_handle(), Some(list))
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = acl;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "access-control lists cannot be written on this platform",
            ))
        }
    }

    /// Clears any access-control list on this file.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform call fails.
    pub fn clear_access_control(&self) -> std::io::Result<()> {
        self.set_access_control(&AccessControl::None)
    }

    /// Returns the account this file belongs to.
    ///
    /// Read through the handle, so it answers about the object this host has open rather than
    /// about whatever the name reaches now. On Unix the account is the user and the group; on
    /// Windows it is the owning security identifier.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform call fails.
    pub fn owner(&self) -> std::io::Result<FileOwner> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd as _;

            let stat = rustix::fs::fstat(self.file.as_fd())?;
            Ok(FileOwner {
                user: stat.st_uid,
                group: stat.st_gid,
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            Ok(FileOwner::from_account(crate::windows::read_owner(
                self.file.as_handle(),
            )?))
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "the account a file belongs to cannot be read on this platform",
            ))
        }
    }

    /// Gives this file to an account.
    ///
    /// A host that is not the superuser can give a file away to no user but the one that owns it
    /// already, and to no group it does not belong to; on Windows giving a file to another account
    /// needs a privilege this service does not hold. So this fails where the platform refuses it
    /// and the caller decides what a refusal means. On Linux the call takes the set-user and
    /// set-group bits off the file, so a caller that carries a mode across sets it after this.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform call fails.
    pub fn set_owner(&self, owner: &FileOwner) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd as _;

            rustix::fs::fchown(
                self.file.as_fd(),
                Some(rustix::fs::Uid::from_raw(owner.user)),
                Some(rustix::fs::Gid::from_raw(owner.group)),
            )
            .map_err(std::io::Error::from)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle as _;

            crate::windows::set_owner(self.file.as_handle(), owner.account())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = owner;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a file cannot be given to an account on this platform",
            ))
        }
    }

    /// Rereads the object's identity, length and kind through the handle.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::IdentityChanged`] when the identity has changed, or the policy failure
    /// when the object is no longer the kind it must be.
    pub fn revalidate(&mut self) -> Result<u64, Escape> {
        let metadata = self.file.metadata().map_err(|error| Escape::Unopenable {
            component: self.identity.to_string(),
            detail: error.to_string(),
        })?;
        self.policy.check(&metadata, "the authorised file")?;
        let found = ObjectIdentity {
            device: metadata.dev(),
            file_id: metadata.ino(),
        };
        if found != self.identity {
            return Err(Escape::IdentityChanged {
                detail: format!(
                    "the authorised file was {} and this handle now names {found}",
                    self.identity
                ),
            });
        }
        self.byte_len = metadata.len();
        Ok(self.byte_len)
    }

    /// Checks that this handle names the object whose identity was recorded earlier.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::IdentityChanged`] when the identities differ.
    pub fn check_identity(&self, expected: ObjectIdentity) -> Result<(), Escape> {
        if expected == self.identity {
            Ok(())
        } else {
            Err(Escape::IdentityChanged {
                detail: format!(
                    "this file was recorded as {expected} and now names {}",
                    self.identity
                ),
            })
        }
    }

    /// Refuses a caller from another environment.
    ///
    /// # Errors
    ///
    /// Returns [`Escape::WrongEnvironment`] when the identities differ.
    pub fn check_environment(&self, environment_id: EnvironmentId) -> Result<(), Escape> {
        if environment_id == self.environment_id {
            Ok(())
        } else {
            Err(Escape::WrongEnvironment {
                holder: self.environment_id.to_string(),
                named: environment_id.to_string(),
            })
        }
    }
}

/// How strictly a directory's access rules are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privacy {
    /// Only this user may reach the directory.
    OwnerOnly,
    /// Only this user may reach it, and nothing above it can widen it later.
    ///
    /// This is the check for the directory that is the boundary of the service's own storage. On
    /// Unix it is the same check: a directory's mode is its own, and the directory above it cannot
    /// change it. On Windows a list can be inherited, so a boundary is additionally required to
    /// hold a protected list, which is what stops the user profile above from propagating an entry
    /// into it.
    Boundary,
    /// Only this user may reach the directory or change anything in it, and nothing but its mode
    /// says otherwise.
    ///
    /// This is what a removal inside a directory rests on when it has to bound who could have put
    /// something else at a name there: nobody but a process of this same account. It is
    /// [`Self::OwnerOnly`], and on Apple platforms the directory carries no access-control list
    /// either, because a list there can admit an account the mode bits do not mention. A Linux list
    /// is bounded by the mode's own group bits, which the owner-only mode already requires to be
    /// clear, so there is nothing more to ask there. On Windows it is the same check as
    /// [`Self::OwnerOnly`].
    Exclusive,
}

fn directory_identity(directory: &Dir, what: &Path) -> Result<ObjectIdentity, Escape> {
    let metadata = directory
        .dir_metadata()
        .map_err(|error| Escape::Unopenable {
            component: what.display().to_string(),
            detail: error.to_string(),
        })?;
    if !metadata.is_dir() {
        return Err(Escape::WrongKind {
            detail: format!("{} is not a directory", what.display()),
        });
    }
    Ok(ObjectIdentity {
        device: metadata.dev(),
        file_id: metadata.ino(),
    })
}

/// Says which filesystem an identity names, for a refusal.
fn describe_filesystem(filesystem: Option<FilesystemId>) -> String {
    match filesystem {
        None => "a filesystem that was not recorded".to_owned(),
        Some(filesystem) if filesystem.is_none() => {
            "a filesystem that reports no identity".to_owned()
        }
        Some(filesystem) => format!("the filesystem {filesystem}"),
    }
}

/// Returns the mount an open directory was resolved through.
///
/// The kernel's own answer: `statx` carries the mount a handle was resolved through, which is what
/// tells a bind mount from the tree it was made from. A kernel too old to carry it reports so in
/// the mask, and then this refuses rather than comparing device numbers a bind mount would
/// satisfy.
#[cfg(target_os = "linux")]
fn mount_of_handle(handle: impl std::os::fd::AsFd, what: &str) -> Result<MountId, Escape> {
    let stat = rustix::fs::statx(
        handle,
        "",
        rustix::fs::AtFlags::EMPTY_PATH,
        rustix::fs::StatxFlags::MNT_ID,
    )
    .map_err(|error| Escape::Unopenable {
        component: what.to_owned(),
        detail: error.to_string(),
    })?;
    mount_reported(
        stat.stx_mask,
        stat.stx_mnt_id,
        rustix::fs::makedev(stat.stx_dev_major, stat.stx_dev_minor),
        what,
    )
}

/// Turns what the kernel said it filled in into a mount, or into a refusal.
///
/// The kernel reports which fields it answered. One too old to carry the mount leaves this one
/// out, and then every object answers the same and the comparison says yes to everything. A caller
/// that asked to stay on one mount is told this host cannot tell, rather than being given a
/// comparison that cannot fail.
#[cfg(target_os = "linux")]
fn mount_reported(mask: u32, mount: u64, device: u64, what: &str) -> Result<MountId, Escape> {
    if mask & rustix::fs::StatxFlags::MNT_ID.bits() == 0 {
        return Err(Escape::Unopenable {
            component: what.to_owned(),
            detail: "this host does not report which mount an object was resolved through, and \
                     an authority confined to one mount cannot be established without it"
                .to_owned(),
        });
    }
    Ok(MountId { mount, device })
}

/// Returns the mount an open directory was resolved through.
#[cfg(target_os = "linux")]
fn mount_of(directory: &Dir, what: &str) -> Result<MountId, Escape> {
    mount_of_handle(directory, what)
}

/// Returns the mount an open file was resolved through.
#[cfg(target_os = "linux")]
fn mount_of_file(file: &File, what: &str) -> Result<MountId, Escape> {
    mount_of_handle(file, what)
}

/// Returns the device an open directory is on, which is what this platform says about mounts.
#[cfg(not(target_os = "linux"))]
fn mount_of(directory: &Dir, what: &str) -> Result<MountId, Escape> {
    let metadata = directory
        .dir_metadata()
        .map_err(|error| Escape::Unopenable {
            component: what.to_owned(),
            detail: error.to_string(),
        })?;
    Ok(MountId {
        mount: 0,
        device: metadata.dev(),
    })
}

/// Returns the device an open file is on, which is what this platform says about mounts.
#[cfg(not(target_os = "linux"))]
fn mount_of_file(file: &File, what: &str) -> Result<MountId, Escape> {
    let metadata = file.metadata().map_err(|error| Escape::Unopenable {
        component: what.to_owned(),
        detail: error.to_string(),
    })?;
    Ok(MountId {
        mount: 0,
        device: metadata.dev(),
    })
}

/// Reads the device number of the directory an open directory is in, through the open directory
/// itself. Reading it needs search permission on the directory and no descriptor.
///
/// # Errors
///
/// Returns [`Escape::Unopenable`] when the read fails.
#[cfg(unix)]
fn device_above(directory: &Dir, what: &str) -> Result<Option<u64>, Escape> {
    use std::os::fd::AsFd as _;

    rustix::fs::statat(
        directory.as_fd(),
        "..",
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    // Converted as the standard library converts the device of a file's metadata, which is what
    // the identity of a directory records.
    .map(|found| Some(found.st_dev as _))
    .map_err(|error| Escape::Unopenable {
        component: what.to_owned(),
        detail: error.to_string(),
    })
}

/// Says that this platform has no device above to read: a volume keeps its serial wherever it is
/// mounted, so a directory found under another device number there is on another volume.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn device_above(_directory: &Dir, _what: &str) -> Result<Option<u64>, Escape> {
    Ok(None)
}

/// Opens the directory one open directory is in, from its own descriptor.
#[cfg(unix)]
fn parent_of(directory: &Dir, what: &str) -> Result<Dir, Escape> {
    use std::os::fd::{AsFd as _, OwnedFd};

    let held: OwnedFd = rustix::fs::openat(
        directory.as_fd(),
        "..",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| Escape::Unopenable {
        component: what.to_owned(),
        detail: error.to_string(),
    })?;
    Ok(Dir::from_std_file(std::fs::File::from(held)))
}

/// Reports that this platform does not open a directory's parent from its own handle.
#[cfg(not(unix))]
fn parent_of(_directory: &Dir, what: &str) -> Result<Dir, Escape> {
    Err(Escape::Unopenable {
        component: what.to_owned(),
        detail: "this host does not open the directory an open directory is in from its own \
                 handle, so it does not follow a name that leads above one"
            .to_owned(),
    })
}

/// Opens one component of a descent, reporting it by the path walked so far.
fn open_step(parent: &Dir, component: &str, walked: &str) -> Result<Dir, Escape> {
    let opened = parent
        .open_dir_nofollow(component)
        .map_err(|error| named(classify(parent, component, &error), walked))?;
    refuse_reparse_point(&opened, walked)?;
    Ok(opened)
}

/// Opens one object in the directory a descent reached, reported by the name the caller gave.
fn open_object_as(
    parent: &Dir,
    component: &str,
    reported: &str,
    options: &OpenOptions,
) -> Result<File, Escape> {
    let opened = parent
        .open_with(component, options)
        .map_err(|error| named(classify_file(parent, component, &error), reported))?;
    refuse_reparse_file(&opened, reported)?;
    Ok(opened)
}

/// Reports a refusal by the whole name the caller gave rather than by the component it reached.
fn named(escape: Escape, reported: &str) -> Escape {
    match escape {
        Escape::Link { .. } => Escape::Link {
            component: reported.to_owned(),
        },
        Escape::NotFound { .. } => Escape::NotFound {
            component: reported.to_owned(),
        },
        Escape::Unopenable { detail, .. } => Escape::Unopenable {
            component: reported.to_owned(),
            detail,
        },
        other => other,
    }
}

/// Opens one path beneath `directory`, refusing a link at its final component.
fn open_directory(directory: &Dir, path: &str) -> Result<Dir, Escape> {
    let opened = directory
        .open_dir_nofollow(path)
        .map_err(|error| classify(directory, path, &error))?;
    refuse_reparse_point(&opened, path)?;
    Ok(opened)
}

/// Opens one object beneath `directory` with the caller's options.
fn open_object(directory: &Dir, path: &str, options: &OpenOptions) -> Result<File, Escape> {
    let opened = directory
        .open_with(path, options)
        .map_err(|error| classify_file(directory, path, &error))?;
    refuse_reparse_file(&opened, path)?;
    Ok(opened)
}

/// Refuses an opened directory that is a reparse point of any tag.
///
/// `cap_std`'s no-follow test on Windows recognises the name-surrogate tags, which covers
/// junctions and symbolic links and not every reparse point. This check is the attribute itself,
/// read from the handle that was opened.
#[cfg(windows)]
fn refuse_reparse_point(directory: &Dir, path: &str) -> Result<(), Escape> {
    use cap_primitives::fs::_WindowsByHandle as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = directory
        .dir_metadata()
        .map_err(|error| classify(directory, path, &error))?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Escape::Link {
            component: path.to_owned(),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn refuse_reparse_point(_directory: &Dir, _path: &str) -> Result<(), Escape> {
    Ok(())
}

/// Refuses an opened file that is a reparse point of any tag.
#[cfg(windows)]
fn refuse_reparse_file(file: &File, path: &str) -> Result<(), Escape> {
    use cap_primitives::fs::_WindowsByHandle as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = file.metadata().map_err(|error| Escape::Unopenable {
        component: path.to_owned(),
        detail: error.to_string(),
    })?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Escape::Link {
            component: path.to_owned(),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn refuse_reparse_file(_file: &File, _path: &str) -> Result<(), Escape> {
    Ok(())
}

/// Checks that a directory belongs to this user and is owner-only.
///
/// The owner and the mode are the same for every strictness here: a Unix directory's mode belongs
/// to the directory, and the one above it cannot widen it. An exclusive directory is asked one
/// more thing on Apple platforms, which is whether a list beside the mode admits anybody.
#[cfg(unix)]
fn owner_only(directory: &Dir, path: &str, privacy: Privacy) -> Result<(), Escape> {
    use cap_std::fs::MetadataExt as _;

    let metadata = directory
        .dir_metadata()
        .map_err(|error| classify(directory, path, &error))?;
    judge_owner_and_mode(metadata.uid(), rustix_uid(), metadata.mode(), path)?;
    if matches!(privacy, Privacy::Exclusive) && carries_access_control(directory) {
        return Err(Escape::WrongKind {
            detail: format!(
                "{path} carries an access-control list, which can admit an account its mode does \
                 not mention"
            ),
        });
    }
    Ok(())
}

/// Judges a directory's owner and mode: this account's own, and admitting nobody else.
///
/// Apart from the call that reads them, so the judgement is proved where no test can reach it
/// through the filesystem: putting another account's name on a directory is a privileged act.
#[cfg(unix)]
fn judge_owner_and_mode(owner: u32, ours: u32, mode: u32, path: &str) -> Result<(), Escape> {
    if owner != ours {
        return Err(Escape::WrongKind {
            detail: format!("{path} belongs to user {owner} and this host runs as {ours}"),
        });
    }
    if mode & 0o077 != 0 {
        return Err(Escape::WrongKind {
            detail: format!(
                "{path} is mode {:o} and a KalaReach directory is owner-only",
                mode & 0o777
            ),
        });
    }
    Ok(())
}

/// Whether a directory carries protection beyond its mode bits, asked of its own handle.
///
/// A call that fails is read as a list, which is the answer that stops a caller relying on the
/// mode alone.
#[cfg(target_os = "macos")]
fn carries_access_control(directory: &Dir) -> bool {
    use std::os::fd::AsFd as _;

    crate::apple::carries_access_control(directory.as_fd())
}

/// A list on this platform is bounded by the mode's own group bits, which the owner-only mode has
/// already required to be clear, so there is no second question to ask.
#[cfg(all(unix, not(target_os = "macos")))]
const fn carries_access_control(_directory: &Dir) -> bool {
    false
}

/// Checks the access-control list of a directory on Windows, which is where its access rules live.
///
/// The check itself is `kr-ipc`'s, because every private directory this host makes carries the
/// same list. The list is read from the handle that was opened, so an existing directory is
/// checked rather than adopted. A list that names any account except the directory's owner, the
/// local system and the administrators group is refused; so is one whose entries this host cannot
/// evaluate. A boundary additionally has to hold a protected list.
#[cfg(not(unix))]
fn owner_only(directory: &Dir, path: &str, privacy: Privacy) -> Result<(), Escape> {
    use std::os::windows::io::AsHandle as _;

    let outcome = kr_ipc::paths::check_access_list(
        directory.as_handle(),
        path,
        matches!(privacy, Privacy::Boundary),
    );
    match outcome {
        Ok(()) => Ok(()),
        Err(kr_ipc::paths::AccessListRefusal::Policy(detail)) => Err(Escape::WrongKind { detail }),
        Err(kr_ipc::paths::AccessListRefusal::Unreadable(detail)) => Err(Escape::Unopenable {
            component: path.to_owned(),
            detail,
        }),
    }
}

#[cfg(unix)]
fn rustix_uid() -> u32 {
    kr_ipc::paths::current_uid()
}

/// Reads an open failure as a link refusal where it was one, and as an open failure otherwise.
///
/// Each platform says it differently. A no-follow open returns `ELOOP` on Linux and on Apple and
/// `EMLINK` on some BSDs; Windows has no `O_NOFOLLOW`, so `cap_std` checks the opened object and
/// returns `ERROR_STOPPED_ON_SYMLINK`, `ERROR_TOO_MANY_LINKS` or `ERROR_CANT_ACCESS_FILE` for a
/// reparse point. Because the list is platform-specific and none of it is guaranteed, the name is
/// also examined without following it: a component that is a link is reported as one whatever the
/// open said, which is the answer a caller has to be able to act on.
fn classify(directory: &Dir, component: &str, error: &std::io::Error) -> Escape {
    let owned = component.to_owned();
    if is_link_errno(error) {
        return Escape::Link { component: owned };
    }
    // Examined without following it. A name replaced between the failed open and this look is
    // reported as whichever it is now, which changes the diagnosis and never the refusal: the open
    // failed either way.
    if directory
        .symlink_metadata(component)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Escape::Link { component: owned };
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        return Escape::NotFound { component: owned };
    }
    Escape::Unopenable {
        component: owned,
        detail: error.to_string(),
    }
}

/// Says why one *file* open failed, telling a directory apart from anything else that refuses.
///
/// Opening a directory is how the other platforms reach this: the open succeeds and the object's
/// own kind, read off the handle, is what refuses it. Windows will not open a directory as a file
/// at all, and the refusal it gives is the same one a denied file gets, so the parent is asked
/// about the name for the diagnosis alone. Whichever the name holds by the time it is asked, the
/// open failed: this chooses the words, never the outcome.
#[cfg(windows)]
fn classify_file(directory: &Dir, component: &str, error: &std::io::Error) -> Escape {
    let escape = classify(directory, component, error);
    if matches!(escape, Escape::Unopenable { .. })
        && directory
            .symlink_metadata(component)
            .is_ok_and(|metadata| metadata.is_dir())
    {
        return Escape::WrongKind {
            detail: format!("{component} is not a regular file"),
        };
    }
    escape
}

/// Says why one file open failed. On this platform a directory opens and its kind refuses it.
#[cfg(not(windows))]
fn classify_file(directory: &Dir, component: &str, error: &std::io::Error) -> Escape {
    classify(directory, component, error)
}

#[cfg(unix)]
fn is_link_errno(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(code) if code == libc::ELOOP || code == libc::EMLINK)
}

#[cfg(windows)]
fn is_link_errno(error: &std::io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_CANT_ACCESS_FILE, ERROR_STOPPED_ON_SYMLINK, ERROR_TOO_MANY_LINKS,
    };

    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_STOPPED_ON_SYMLINK as i32
                || code == ERROR_TOO_MANY_LINKS as i32
                || code == ERROR_CANT_ACCESS_FILE as i32
    )
}

#[cfg(not(any(unix, windows)))]
fn is_link_errno(_error: &std::io::Error) -> bool {
    false
}

/// Refuses to wait on a name replaced with something that has an open-time handshake.
///
/// A named pipe with no writer blocks an ordinary open until one arrives. A service that opened
/// one would stop serving, so the open is non-blocking and the handle's own metadata then decides
/// whether it is a regular file at all.
#[cfg(unix)]
fn no_wait(options: &mut OpenOptions) {
    use cap_std::fs::OpenOptionsExt as _;

    options.custom_flags(libc::O_NONBLOCK);
}

#[cfg(not(unix))]
fn no_wait(_options: &mut OpenOptions) {}

/// Says how a file this host creates is opened, and what it may do to it afterwards.
///
/// The two platforms answer different questions here. On Unix the answer is the mode the file is
/// created with: owner-only, and never executable. On Windows a file has no mode, and what the
/// open decides instead is the access mask the handle carries, which is what says whether this
/// host may later put a destination's own protection on the copy it staged.
#[cfg(unix)]
fn new_file_access(options: &mut OpenOptions) {
    use cap_std::fs::OpenOptionsExt as _;

    options.mode(0o600);
}

/// Opens a created file with the rights needed to give it a destination's protection.
///
/// Windows has no mode bits and no executable bit on a file; a directory's access-control list is
/// what restricts the file, and the staging area carries an owner-only one. What this decides is
/// the handle's own access: reading and writing the content, and `WRITE_DAC` and `WRITE_OWNER`, the
/// two rights a copy needs before it can be given the list and the account of the file it is about
/// to replace. The mask **replaces** what the open would otherwise ask for, so it names the read
/// and the write as well.
///
/// Only a created file asks for this. Opening a file to read it, or to write content into one this
/// host already made, asks for no authority over its protection, and neither of those opens is
/// widened.
#[cfg(windows)]
fn new_file_access(options: &mut OpenOptions) {
    use cap_std::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC, WRITE_OWNER,
    };

    options.access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC | WRITE_OWNER);
}

/// Does nothing: this platform decides neither a mode nor an access mask at creation.
#[cfg(not(any(unix, windows)))]
fn new_file_access(_options: &mut OpenOptions) {}

/// Asks a creation for everything but the right to decide which account the file belongs to.
///
/// `WRITE_OWNER` is the one right in the mask above that a file's own account does not carry by
/// itself: the directory has to grant it. Where it does not, the open is refused entirely, and a
/// service that could not create a file there could neither stage a copy nor take an upload. So
/// the right is dropped and the creation stands; what depends on it refuses where it is reached,
/// which is the rule a destination this host cannot reproduce already follows.
///
/// Returns true when a narrower creation is worth trying.
#[cfg(windows)]
fn new_file_access_without_owner(options: &mut OpenOptions) -> bool {
    use cap_std::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC,
    };

    options.access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC);
    true
}

/// Returns false: no other platform decides an access mask at creation, so there is none to narrow.
#[cfg(not(windows))]
fn new_file_access_without_owner(_options: &mut OpenOptions) -> bool {
    false
}

#[cfg(unix)]
fn create_owner_only_directory(directory: &Dir, path: &str) -> std::io::Result<()> {
    use cap_std::fs::DirBuilderExt as _;

    let mut builder = cap_std::fs::DirBuilder::new();
    builder.mode(0o700);
    directory.create_dir_with(path, &builder)
}

#[cfg(not(unix))]
fn create_owner_only_directory(directory: &Dir, path: &str) -> std::io::Result<()> {
    // The staging root carries the owner-only access-control list and blocks inheritance from
    // above it; a directory created beneath it inherits that list.
    directory.create_dir(path)
}

#[cfg(target_os = "linux")]
fn read_linux_access_control(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::fd::AsFd as _;

    let mut initial = [0_u8; 256];
    match rustix::fs::fgetxattr(fd.as_fd(), "system.posix_acl_access", &mut initial[..]) {
        Ok(size) => Ok(Some(initial[..size].to_vec())),
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => Ok(None),
        Err(rustix::io::Errno::RANGE) => {
            for _ in 0..3 {
                let size = match rustix::fs::fgetxattr_query(fd.as_fd(), "system.posix_acl_access")
                {
                    Ok(size) => size,
                    Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => return Ok(None),
                    Err(err) => return Err(err.into()),
                };
                let mut buf = vec![0_u8; size];
                match rustix::fs::fgetxattr(fd.as_fd(), "system.posix_acl_access", &mut buf) {
                    Ok(read_size) => {
                        buf.truncate(read_size);
                        return Ok(Some(buf));
                    }
                    Err(rustix::io::Errno::RANGE) => continue,
                    Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => return Ok(None),
                    Err(err) => return Err(err.into()),
                }
            }
            Err(std::io::Error::other(
                "access-control list attribute was repeatedly resized during read",
            ))
        }
        Err(err) => Err(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn set_linux_access_control(
    fd: std::os::fd::BorrowedFd<'_>,
    acl: Option<&[u8]>,
) -> std::io::Result<()> {
    use std::os::fd::AsFd as _;

    match acl {
        None => match rustix::fs::fremovexattr(fd.as_fd(), "system.posix_acl_access") {
            Ok(()) | Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => Ok(()),
            Err(err) => Err(err.into()),
        },
        Some(bytes) => rustix::fs::fsetxattr(
            fd.as_fd(),
            "system.posix_acl_access",
            bytes,
            rustix::fs::XattrFlags::empty(),
        )
        .map_err(std::io::Error::from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::Uuid;

    #[cfg(unix)]
    mod climb;

    fn environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([5; 16]))
    }

    fn other_environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([6; 16]))
    }

    fn name(text: &str) -> RelativeName {
        RelativeName::parse(text).expect("a valid relative name")
    }

    #[test]
    fn an_absolute_name_is_not_relative() {
        assert!(matches!(
            RelativeName::parse("/etc/passwd"),
            Err(Escape::NotRelative { .. })
        ));
        assert!(matches!(
            RelativeName::parse("\\\\server\\share"),
            Err(Escape::NotRelative { .. })
        ));
        assert!(matches!(
            RelativeName::parse("C:/Windows/System32"),
            Err(Escape::NotRelative { .. })
        ));
        assert!(matches!(
            RelativeName::parse("C:notes.txt"),
            Err(Escape::NotRelative { .. })
        ));
    }

    #[test]
    fn a_traversal_segment_is_refused_wherever_it_appears() {
        assert_eq!(RelativeName::parse(".."), Err(Escape::ParentSegment));
        assert_eq!(RelativeName::parse("a/../b"), Err(Escape::ParentSegment));
        assert_eq!(RelativeName::parse("a/b/.."), Err(Escape::ParentSegment));
        assert_eq!(RelativeName::parse("./a"), Err(Escape::CurrentSegment));
        assert_eq!(RelativeName::parse("a//b"), Err(Escape::EmptyComponent));
        assert_eq!(RelativeName::parse(""), Err(Escape::Empty));
    }

    #[test]
    fn a_device_name_never_becomes_a_storage_path() {
        for text in [
            "NUL", "nul", "con", "CON.txt", "aux.png", "com1", "LPT9.dat", "prn",
        ] {
            assert!(
                matches!(RelativeName::parse(text), Err(Escape::ReservedName { .. })),
                "{text} should be refused"
            );
        }
        // A name that merely starts with those letters is an ordinary file.
        assert!(RelativeName::parse("console.log").is_ok());
        assert!(RelativeName::parse("nullable.json").is_ok());
    }

    #[test]
    fn a_name_windows_would_rewrite_is_refused() {
        for text in ["report.", "report ", "a/b./c"] {
            assert!(
                matches!(RelativeName::parse(text), Err(Escape::ForbiddenByte { .. })),
                "{text} should be refused"
            );
        }
    }

    #[test]
    fn a_control_byte_or_a_stream_name_is_refused() {
        assert!(matches!(
            RelativeName::parse("a\0b"),
            Err(Escape::ForbiddenByte { .. })
        ));
        assert!(matches!(
            RelativeName::parse("a\nb"),
            Err(Escape::ForbiddenByte { .. })
        ));
        assert!(matches!(
            RelativeName::parse("notes.txt:hidden"),
            Err(Escape::NotRelative { .. })
        ));
    }

    #[test]
    fn a_name_longer_than_the_bound_is_refused() {
        let component = "x".repeat(MAX_COMPONENT_LEN + 1);
        assert!(matches!(
            RelativeName::parse(&component),
            Err(Escape::TooLong { .. })
        ));
        let long = std::iter::repeat_n("y".repeat(MAX_COMPONENT_LEN), 20)
            .collect::<Vec<_>>()
            .join("/");
        assert!(matches!(
            RelativeName::parse(&long),
            Err(Escape::TooLong { .. })
        ));
    }

    #[test]
    fn a_descendant_opens_and_revalidates_through_its_handle() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::write(root.path().join("payload.bin"), b"hello").expect("writes");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let mut file = authority
            .open_read(&name("payload.bin"), ObjectPolicy::ReadableFile)
            .expect("opens the descendant");
        assert_eq!(file.byte_len(), 5);
        assert_eq!(file.revalidate().expect("revalidates"), 5);
        file.check_identity(file.identity()).expect("same object");
        assert!(matches!(
            file.check_identity(ObjectIdentity {
                device: 0,
                file_id: 0
            }),
            Err(Escape::IdentityChanged { .. })
        ));
    }

    #[test]
    fn a_handle_refuses_another_environment() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        authority
            .check_environment(environment())
            .expect("its own environment");
        assert!(matches!(
            authority.check_environment(other_environment()),
            Err(Escape::WrongEnvironment { .. })
        ));
        let file = authority.create_new(&name("payload.bin")).expect("creates");
        assert!(matches!(
            file.check_environment(other_environment()),
            Err(Escape::WrongEnvironment { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_that_leaves_the_directory_is_refused() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let outside = kr_ipc::testing::PrivateTempDir::create();
        std::fs::write(outside.path().join("secret"), b"not yours").expect("writes");
        std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("link"))
            .expect("links");
        std::os::unix::fs::symlink(outside.path(), root.path().join("elsewhere")).expect("links");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(matches!(
            authority.open_read(&name("link"), ObjectPolicy::ReadableFile),
            Err(Escape::Link { .. })
        ));
        assert!(matches!(
            authority.open_read(&name("elsewhere/secret"), ObjectPolicy::ReadableFile),
            Err(Escape::Link { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_that_stays_inside_the_directory_is_refused_too() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::write(root.path().join("payload.bin"), b"hello").expect("writes");
        std::os::unix::fs::symlink("payload.bin", root.path().join("alias")).expect("links");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(
            matches!(
                authority.open_read(&name("alias"), ObjectPolicy::ReadableFile),
                Err(Escape::Link { .. })
            ),
            "the policy follows no link, inside or out"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_created_payload_file_is_owner_only_and_not_executable() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        authority.create_new(&name("payload.bin")).expect("creates");
        let mode = std::fs::metadata(root.path().join("payload.bin"))
            .expect("exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "mode was {mode:o}");
        assert_eq!(mode & 0o111, 0, "no executable bit");
    }

    #[test]
    fn an_exclusive_create_refuses_an_existing_name() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::write(root.path().join("payload.bin"), b"already here").expect("writes");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(authority.create_new(&name("payload.bin")).is_err());
        assert_eq!(
            std::fs::read(root.path().join("payload.bin")).expect("still there"),
            b"already here"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_exclusive_create_never_follows_a_link_to_a_file_outside() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let outside = kr_ipc::testing::PrivateTempDir::create();
        let target = outside.path().join("victim");
        std::fs::write(&target, b"untouched").expect("writes");
        std::os::unix::fs::symlink(&target, root.path().join("payload.bin")).expect("links");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(authority.create_new(&name("payload.bin")).is_err());
        assert_eq!(std::fs::read(&target).expect("still there"), b"untouched");
    }

    #[cfg(unix)]
    #[test]
    fn a_payload_file_with_a_second_name_is_refused() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::write(root.path().join("payload.bin"), b"hello").expect("writes");
        std::fs::hard_link(
            root.path().join("payload.bin"),
            root.path().join("second-name"),
        )
        .expect("links");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(matches!(
            authority.open_write(&name("payload.bin")),
            Err(Escape::WrongKind { .. })
        ));
        // A file the host only reads may carry more than one name.
        authority
            .open_read(&name("payload.bin"), ObjectPolicy::ReadableFile)
            .expect("a readable file is not refused for its links");
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_not_a_regular_file_and_does_not_hold_the_open() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let path = root.path().join("payload.bin");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(status.success(), "mkfifo failed");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(matches!(
            authority.open_read(&name("payload.bin"), ObjectPolicy::ReadableFile),
            Err(Escape::WrongKind { .. })
        ));
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::create_dir(root.path().join("inner")).expect("creates");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        assert!(matches!(
            authority.open_read(&name("inner"), ObjectPolicy::ReadableFile),
            Err(Escape::WrongKind { .. })
        ));
    }

    #[test]
    fn a_reopened_scope_at_a_replaced_path_is_refused() {
        let parent = kr_ipc::testing::PrivateTempDir::create();
        let original = parent.path().join("scope");
        std::fs::create_dir(&original).expect("creates");
        let first =
            AuthorisedDirectory::open_root(environment(), &original).expect("opens the root");
        let recorded = first.recorded().expect("reads its identity");
        drop(first);
        // The recorded tree is renamed away and an unrelated one takes its name.
        std::fs::rename(&original, parent.path().join("moved")).expect("renames");
        std::fs::create_dir(&original).expect("creates a different directory");
        let second =
            AuthorisedDirectory::open_root(environment(), &original).expect("opens the root");
        assert!(matches!(
            second.check_recorded(recorded),
            Err(Escape::IdentityChanged { .. })
        ));
        // The same tree under its new name is the one the grant was recorded for.
        let moved = AuthorisedDirectory::open_root(environment(), &parent.path().join("moved"))
            .expect("opens the root");
        assert_eq!(
            moved.check_recorded(recorded).expect("the same object"),
            Settled::AsRecorded
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_under_another_device_number_is_the_recorded_one_on_its_own_filesystem() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let found = authority.recorded().expect("reads its identity");
        assert_eq!(
            authority.check_recorded(found).expect("as recorded"),
            Settled::AsRecorded
        );

        // The filesystem was recorded under another device number: the same directory.
        let renumbered = RecordedIdentity::from_parts(
            found.object.device.wrapping_add(1),
            found.object.file_id,
            found.filesystem,
        );
        assert_eq!(
            authority.check_recorded(renumbered).expect("renumbered"),
            Settled::Revised {
                was: renumbered,
                now: found
            }
        );

        // Another directory is refused under either number.
        for device in [found.object.device, renumbered.object.device] {
            let other = RecordedIdentity::from_parts(
                device,
                found.object.file_id.wrapping_add(1),
                found.filesystem,
            );
            assert!(
                matches!(
                    authority.check_recorded(other),
                    Err(Escape::IdentityChanged { .. })
                ),
                "{other}"
            );
        }
    }

    /// A filesystem that reports an identity is told from another one that gives the directory the
    /// same numbers, and a filesystem that reports none is decided by the numbers alone.
    #[test]
    fn a_directory_is_refused_on_another_filesystem_that_gives_it_the_recorded_numbers() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let found = authority.recorded().expect("reads its identity");
        let filesystem = found.filesystem.expect("the filesystem was read");
        if !filesystem.is_none() {
            let elsewhere = RecordedIdentity {
                object: found.object,
                filesystem: Some(FilesystemId::from_bytes([0xee; FilesystemId::LEN])),
            };
            assert!(matches!(
                authority.check_recorded(elsewhere),
                Err(Escape::IdentityChanged { .. })
            ));
        }
        // The record of a directory made before filesystems were recorded is decided by the
        // numbers, and takes the filesystem found.
        let legacy = RecordedIdentity {
            object: found.object,
            filesystem: None,
        };
        assert_eq!(
            authority
                .check_recorded(legacy)
                .expect("a record without a filesystem"),
            Settled::Revised {
                was: legacy,
                now: found
            }
        );
    }

    /// The device of the directory above is read through the directory itself, which needs search
    /// permission on it and not read permission: a scope root in a directory its account may pass
    /// through and not list is still found on the filesystem of the one above it.
    #[cfg(unix)]
    #[test]
    fn the_directory_above_gives_its_device_without_being_readable() {
        use std::os::unix::fs::PermissionsExt as _;

        let above = kr_ipc::testing::PrivateTempDir::create();
        let root = above.path().join("scope");
        std::fs::create_dir(&root).expect("creates the root");
        let authority =
            AuthorisedDirectory::open_root(environment(), &root).expect("opens the root");
        let found = authority.recorded().expect("reads its identity");
        let renumbered = RecordedIdentity::from_parts(
            found.object.device.wrapping_add(1),
            found.object.file_id,
            found.filesystem,
        );
        // A directory that is searchable and not readable: write and search, for its owner.
        std::fs::set_permissions(above.path(), std::fs::Permissions::from_mode(0o300))
            .expect("takes the read permission away");
        let unreadable = std::fs::read_dir(above.path()).is_err();
        let checked = authority.check_recorded(renumbered);
        std::fs::set_permissions(above.path(), std::fs::Permissions::from_mode(0o700))
            .expect("gives it back");
        // An account that reads whatever it likes (root) cannot show the difference.
        if unreadable {
            assert_eq!(
                checked.expect("the same directory"),
                Settled::Revised {
                    was: renumbered,
                    now: found
                }
            );
        }
    }

    #[test]
    fn a_subdirectory_is_created_once_and_opened_thereafter() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        // A tree is created one level at a time, each against the authority the level above
        // returned: a creation names one entry in the directory whose handle is held.
        let outer = authority
            .create_subdirectory(&name("a"))
            .expect("creates the first level");
        let first = outer
            .create_subdirectory(&name("b"))
            .expect("creates the second");
        let second = outer
            .create_subdirectory(&name("b"))
            .expect("opens the same directory");
        assert_eq!(first.identity(), second.identity());
        // A read may still name a path, and it finds the same object.
        let opened = authority.subdirectory(&name("a/b")).expect("opens it");
        assert_eq!(opened.identity(), first.identity());
    }

    #[test]
    fn a_created_directory_names_one_entry() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");

        assert!(matches!(
            authority.create_subdirectory(&name("a/b")),
            Err(Escape::NotSingleComponent { .. })
        ));
        assert!(!root.path().join("a").exists(), "and created nothing");
    }

    #[cfg(unix)]
    #[test]
    fn a_created_subdirectory_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        authority
            .create_subdirectory(&name("staged"))
            .expect("creates");
        let mode = std::fs::metadata(root.path().join("staged"))
            .expect("exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "mode was {mode:o}");
    }

    #[test]
    fn a_rename_between_authorities_moves_the_object_it_opened() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let incomplete = authority
            .create_subdirectory(&name("incomplete"))
            .expect("creates");
        let complete = authority
            .create_subdirectory(&name("complete"))
            .expect("creates");
        {
            use std::io::Write as _;
            let mut file = incomplete
                .create_new(&name("staged.part"))
                .expect("creates")
                .into_handle();
            file.write_all(b"verified").expect("writes");
        }
        incomplete
            .rename_into(
                &name("staged.part"),
                &complete,
                &name("published.bin"),
                || ControlFlow::<std::convert::Infallible>::Continue(()),
            )
            .expect("renames");
        assert!(
            !incomplete
                .occupied(&name("staged.part"))
                .expect("the storage answers")
        );
        assert!(
            complete
                .occupied(&name("published.bin"))
                .expect("the storage answers")
        );
        assert_eq!(
            std::fs::read(root.path().join("complete").join("published.bin")).expect("reads"),
            b"verified"
        );
    }

    #[test]
    fn removing_an_absent_name_succeeds() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        authority.remove(&name("never-there")).expect("succeeds");
    }

    #[test]
    fn a_grant_path_is_built_from_the_authority_not_from_the_caller() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let path = authority.host_path(&name("complete/payload.bin"));
        assert!(path.starts_with(root.path()));
        assert!(path.ends_with("complete/payload.bin"));
    }

    /// A host that will not say which mount an object was resolved through cannot be confined to
    /// one, and says so instead of comparing something that cannot differ.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_the_kernel_did_not_report_is_a_refusal_rather_than_a_comparison() {
        let reported = rustix::fs::StatxFlags::MNT_ID.bits();
        let mount = mount_reported(reported, 42, 7, "a directory").expect("a reported mount");
        assert_eq!(
            mount,
            mount_reported(reported, 42, 7, "the same directory").expect("the same answer"),
            "one reported mount answers the same twice"
        );
        assert_ne!(
            mount,
            mount_reported(reported, 43, 7, "another directory").expect("another mount"),
            "two mounts of one device are two mounts, which is what a bind mount is"
        );
        let refusal = mount_reported(0, 0, 7, "a directory")
            .expect_err("a kernel that reported no mount is not a mount of its own");
        assert!(
            matches!(refusal, Escape::Unopenable { ref detail, .. } if detail.contains("does not report which mount")),
            "the refusal says the host cannot tell: {refusal}"
        );
    }

    /// An empty-directory removal leaves a directory anything was put into, and everything in it,
    /// and takes the directory away once it is empty.
    #[test]
    fn an_empty_directory_removal_leaves_whatever_was_put_inside() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::create_dir(root.path().join("made")).expect("a directory");
        std::fs::write(root.path().join("made/theirs"), b"theirs\n").expect("somebody's file");
        let authority =
            AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the root");
        let made = authority.subdirectory(&name("made")).expect("opens it");
        let refusal = remove_empty(authority.handle(), OsStr::new("made"), made, "made", false)
            .expect_err("a directory with something in it is not empty");
        assert!(matches!(refusal, Escape::Unopenable { .. }), "{refusal}");
        assert_eq!(
            std::fs::read(root.path().join("made/theirs")).expect("the file is still there"),
            b"theirs\n"
        );
        std::fs::remove_file(root.path().join("made/theirs")).expect("emptied");
        let made = authority.subdirectory(&name("made")).expect("opens it");
        remove_empty(authority.handle(), OsStr::new("made"), made, "made", false)
            .expect("an empty directory goes");
        assert!(!root.path().join("made").exists());
    }

    /// A directory another account owns is never one this host may remove anything from, whatever
    /// its mode says. No test can reach this through the filesystem, because putting another
    /// account's name on a directory is a privileged act, so the judgement is proved here.
    #[cfg(unix)]
    #[test]
    fn a_directory_another_account_owns_is_refused_whatever_its_mode() {
        for mode in [0o700, 0o755, 0o777] {
            let refusal = judge_owner_and_mode(0, 501, mode, "staged")
                .expect_err("another account's directory is not this account's own");
            assert!(
                matches!(refusal, Escape::WrongKind { ref detail } if detail.contains("belongs to user 0")),
                "the refusal names the owner: {refusal}"
            );
        }
        judge_owner_and_mode(501, 501, 0o700, "staged")
            .expect("this account's own directory, admitting nobody else, is accepted");
    }

    /// A mode that lets any other account in at all is refused, whoever owns the directory.
    #[cfg(unix)]
    #[test]
    fn a_mode_that_admits_another_account_is_refused() {
        for mode in [0o750, 0o705, 0o770, 0o777, 0o701, 0o710, 0o740, 0o704] {
            let refusal = judge_owner_and_mode(501, 501, mode, "staged")
                .expect_err("a mode that admits somebody else");
            assert!(
                matches!(refusal, Escape::WrongKind { ref detail } if detail.contains("owner-only")),
                "{mode:o}: {refusal}"
            );
        }
    }

    /// The identities of a directory and of every directory above it, nearest first, read the way
    /// a path reads them: `stat` of the name with one more `..` at each step, until a step gives
    /// the directory it began at. Nothing this crate reads a chain with is used.
    #[cfg(unix)]
    fn identities_by_name(start: &Path) -> Vec<ObjectIdentity> {
        use std::os::unix::fs::MetadataExt;

        let mut found: Vec<ObjectIdentity> = Vec::new();
        let mut name = start.to_path_buf();
        loop {
            let metadata = std::fs::metadata(&name).expect("a directory on the way up is read");
            let identity = ObjectIdentity {
                device: MetadataExt::dev(&metadata),
                file_id: MetadataExt::ino(&metadata),
            };
            if found.last() == Some(&identity) {
                let root = std::fs::metadata("/").expect("the root is read");
                assert_eq!(
                    found.last(),
                    Some(&ObjectIdentity {
                        device: MetadataExt::dev(&root),
                        file_id: MetadataExt::ino(&root),
                    }),
                    "set-up: the identity this climb by name stops at is that of `/`"
                );
                return found;
            }
            found.push(identity);
            assert!(found.len() < 4096, "the climb by name reaches a top");
            name.push("..");
        }
    }

    /// The chain a start gives when it is held the way the worker holds it.
    #[cfg(unix)]
    fn chain_of_held(held: &StartDirectory) -> Result<Vec<ObjectIdentity>, ChainStop> {
        let directory = dir_from_descriptor(held).expect("a copy of the descriptor");
        identity_chain_from(directory).map(|chain| chain.identities().to_vec())
    }

    /// Takes the mode of a directory away and gives the usual one back when it is dropped, so that
    /// the folder it is in can be removed.
    #[cfg(unix)]
    struct Locked(PathBuf);

    #[cfg(unix)]
    impl Locked {
        fn make(directory: &Path, mode: u32) -> Self {
            use std::os::unix::fs::PermissionsExt as _;

            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))
                .expect("takes a right away");
            Self(directory.to_path_buf())
        }
    }

    #[cfg(unix)]
    impl Drop for Locked {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;

            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// Where a held start is moved to by [`moved_under_another_folder`].
    #[cfg(unix)]
    struct Moved {
        held: StartDirectory,
        /// The folder the start was moved under.
        under: PathBuf,
        /// The start's name where it is now.
        now: PathBuf,
        /// The name the start had, which a new folder has taken.
        before: PathBuf,
    }

    /// Holds a start the way the worker holds it, moves it under another folder and makes a new
    /// folder at the name it had: what a name says about it is then not what the descriptor says.
    #[cfg(unix)]
    fn moved_under_another_folder(tree: &Path) -> Moved {
        let before = tree.join("first").join("start");
        let under = tree.join("second");
        std::fs::create_dir_all(&before).expect("the start");
        std::fs::create_dir(&under).expect("the folder it is moved under");
        let held = open_start_directory(&before).expect("the start opens");
        let now = under.join("start");
        std::fs::rename(&before, &now).expect("the start is moved");
        std::fs::create_dir(&before).expect("a new folder takes its old name");
        Moved {
            held,
            under,
            now,
            before,
        }
    }

    /// KR-REQ-14.32: a directory held open the way a start is held gives the identity of the
    /// directory and of every directory above it, nearest first; they are the numbers the file
    /// system gives each of them by name, and the directory the daemon opens for the same path
    /// gives the same chain.
    #[cfg(unix)]
    #[test]
    fn an_open_descriptor_reads_the_chain_the_daemon_reads() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let start = top.path().join("one").join("two");
        std::fs::create_dir_all(&start).expect("two directories");
        let held = open_start_directory(&start).expect("the start opens");
        let from_descriptor = chain_of_held(&held).expect("the chain is read");

        let opened = AuthorisedDirectory::open_root(environment(), &start).expect("opens");
        let from_open_root = identity_chain_from(opened.handle().try_clone().expect("a copy"))
            .expect("the daemon's chain is read")
            .identities()
            .to_vec();

        let expected = identities_by_name(&start);
        assert!(
            expected.len() >= 3,
            "the start, a folder above it and the top"
        );
        assert_eq!(from_descriptor, expected);
        assert_eq!(from_open_root, expected);
    }

    /// KR-REQ-14.32: a descriptor that is not a directory is not entered and gives no chain.
    #[cfg(unix)]
    #[test]
    fn a_descriptor_that_is_not_a_directory_gives_no_chain() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let file = top.path().join("a-file");
        std::fs::write(&file, b"a file\n").expect("a file");
        let refused = open_start_directory(&file).expect_err("a file is not entered");
        assert_eq!(refused.kind(), std::io::ErrorKind::NotADirectory);

        let held = std::os::fd::OwnedFd::from(std::fs::File::open(&file).expect("the file opens"));
        assert_eq!(
            chain_of_held(&held),
            Err(ChainStop::NothingOpens),
            "a descriptor of a file is not read as a directory"
        );
    }

    /// KR-REQ-14.32: a chain of the start and as many parents as the climb makes at most is read,
    /// and one parent more is a stop and not a chain that ends short of the top.
    #[cfg(unix)]
    #[test]
    fn a_chain_of_the_longest_climb_is_read_and_one_parent_more_is_not() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let own = chain_of_held(&open_start_directory(top.path()).expect("the top opens"))
            .expect("the chain is read")
            .len();
        let levels = MAX_CLIMB + 1 - own;
        let nested = |depth: usize| {
            let mut path = top.path().to_path_buf();
            for _ in 0..depth {
                path.push("d");
            }
            std::fs::create_dir_all(&path).expect("the nested folders");
            path
        };

        let longest = chain_of_held(&open_start_directory(&nested(levels)).expect("opens"))
            .expect("a chain of the start and the most parents is read");
        assert_eq!(longest.len(), MAX_CLIMB + 1);
        assert_eq!(
            chain_of_held(&open_start_directory(&nested(levels + 1)).expect("opens")),
            Err(ChainStop::ClimbStopped),
            "one parent more is not the top"
        );
    }

    /// KR-REQ-14.32: the chain of a held start is the chain of the directory the descriptor holds,
    /// and not the chain of the name it was opened by: the start is moved under another folder and
    /// a new folder takes its old name, and the chain is the moved start's.
    #[cfg(unix)]
    #[test]
    fn a_chain_read_from_a_descriptor_is_the_descriptors_and_not_the_names() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let moved = moved_under_another_folder(top.path());

        let chain = chain_of_held(&moved.held).expect("the chain is read");
        assert_eq!(chain, identities_by_name(&moved.now));
        let by_the_old_name = identities_by_name(&moved.before);
        assert_ne!(
            chain[0], by_the_old_name[0],
            "not the folder at the old name"
        );
        assert_ne!(
            chain[1], by_the_old_name[1],
            "not the parent of the old name"
        );
    }

    /// KR-REQ-14.32: the same race, with the folder the start was moved under one this account may
    /// search and not read: the climb goes through it. Where the probe gets through, a mode stops
    /// nothing, and the case then stands down and says so.
    #[cfg(unix)]
    #[test]
    fn a_chain_read_from_a_descriptor_goes_through_a_folder_that_may_be_searched_and_not_read() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let moved = moved_under_another_folder(top.path());
        let expected = identities_by_name(&moved.now);

        let _locked = Locked::make(&moved.under, 0o300);
        if std::fs::read_dir(&moved.under).is_ok() {
            kr_ipc::testing::stand_down(
                "NOT RUN: the probe got through, so the account's rights do not bind here: a \
                 folder with mode 0o300 was read, so the assertions that a climb goes through a \
                 folder that may be searched and not read did not run",
            );
            return;
        }
        assert_eq!(
            chain_of_held(&moved.held),
            Ok(expected),
            "the climb opens the parent from the start's own descriptor with the right to search"
        );
    }

    /// KR-REQ-14.32: a step of the climb that fails stops it, and no chain is made from the names:
    /// a folder above the start loses the right to be searched after the start was held, and the
    /// climb gives a stop where the names would still give a chain.
    #[cfg(unix)]
    #[test]
    fn a_climb_step_that_fails_stops_the_climb_and_reads_no_name() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let start = top.path().join("y").join("x").join("a");
        std::fs::create_dir_all(&start).expect("the start under two folders");
        let held = open_start_directory(&start).expect("the start opens");
        let by_name = identities_by_name(&start);

        let _locked = Locked::make(&top.path().join("y").join("x"), 0o000);
        if std::fs::metadata(start.as_path()).is_ok() {
            kr_ipc::testing::stand_down(
                "NOT RUN: the probe got through, so the account's rights do not bind here: a look \
                 below a folder with mode 0o000 succeeded, so the assertions that a climb stops at \
                 a folder that may not be searched did not run",
            );
            return;
        }
        assert!(by_name.len() >= 4, "the names would still give a chain");
        assert_eq!(chain_of_held(&held), Err(ChainStop::ClimbStopped));

        // The same after the name has changed: another start is moved under a folder that loses
        // the right to be searched, a new folder takes its old name, and the new folder's parents
        // are not made into the chain.
        let moved = moved_under_another_folder(&top.path().join("z"));
        let new_folders_chain = identities_by_name(&moved.before);
        let _locked_again = Locked::make(&moved.under, 0o000);
        assert_eq!(chain_of_held(&moved.held), Err(ChainStop::ClimbStopped));
        assert!(
            new_folders_chain.len() >= 3,
            "the new folder's names would give a chain a fallback could complete"
        );
    }

    /// KR-REQ-14.32: a step armed to fail fails once, for the start it was armed for and no other,
    /// with every permission as it was: the climb then stops where the names would give a chain.
    #[cfg(unix)]
    #[test]
    fn a_climb_step_made_to_fail_fails_once_and_only_for_the_start_it_was_armed_for() {
        let top = kr_ipc::testing::PrivateTempDir::create();
        let start = top.path().join("one").join("two");
        let other = top.path().join("one").join("three");
        std::fs::create_dir_all(&start).expect("the start");
        std::fs::create_dir_all(&other).expect("another start");
        let held = open_start_directory(&start).expect("the start opens");
        let other_held = open_start_directory(&other).expect("another start opens");
        let by_name = identities_by_name(&start);
        let first = by_name[0];

        // The daemon's look climbs on a thread other than the one that armed the step, so both
        // climbs here run on threads of their own. Each thread is a plain one that sends its
        // result, read for thirty seconds at most: a thread that never answers is a failed
        // assertion here, and a scope that joined it would wait as long as it did.
        fn on_another_thread(held: &StartDirectory) -> Result<Vec<ObjectIdentity>, ChainStop> {
            let copy = held.try_clone().expect("a copy of the descriptor");
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = send.send(chain_of_held(&copy));
            });
            receive
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the climb ended within thirty seconds")
        }

        let armed = testing::fail_a_climb_step(first, 1);
        assert_eq!(
            on_another_thread(&other_held).map(|chain| chain.len()),
            Ok(by_name.len()),
            "another start sees nothing of it"
        );
        let made = testing::climb_steps_made(first);
        assert_eq!(on_another_thread(&held), Err(ChainStop::ClimbStopped));
        assert_eq!(
            testing::climb_steps_made(first) - made,
            2,
            "the step from the start and the one that failed"
        );
        assert_eq!(
            chain_of_held(&held),
            Ok(by_name.clone()),
            "it fails once and every permission was as it was"
        );
        drop(armed);
        assert_eq!(chain_of_held(&held), Ok(by_name));
    }

    /// KR-REQ-14.32: the wire form of an identity carries both numbers unchanged, those with the
    /// high bit set included, and its inverse gives the identity back.
    #[test]
    fn wire_identity_and_its_inverse_round_trip() {
        for (device, file_id) in [
            (0_u64, 0_u64),
            (1, 2),
            (2, 1),
            (u64::MAX, u64::MAX),
            (1 << 63, 1),
            (0xFFFF_FFFF_8000_0001, (1 << 63) | 5),
        ] {
            let identity = ObjectIdentity { device, file_id };
            let wire = wire_identity(identity);
            assert_eq!(wire.device.get(), device);
            assert_eq!(wire.file_id.get(), file_id);
            assert_eq!(identity_from_wire(wire), identity);
        }
        let golden = wire_identity(ObjectIdentity {
            device: 0x0123_4567_89AB_CDEF,
            file_id: 0xFEDC_BA98_7654_3210,
        });
        assert_eq!(
            serde_json::to_string(&golden).expect("encodes"),
            r#"{"device":"81985529216486895","file_id":"18364758544493064720"}"#
        );
        let high = wire_identity(ObjectIdentity {
            device: (1 << 63) | 5,
            file_id: u64::MAX,
        });
        assert_eq!(
            serde_json::to_string(&high).expect("encodes"),
            r#"{"device":"9223372036854775813","file_id":"18446744073709551615"}"#
        );
    }

    /// KR-REQ-14.32: a system that does not name its Windows directory gives an error for the
    /// folder a session starts in when none is named, and the same error at every later ask. The
    /// system is asked once, and no folder stands in for the answer it did not give.
    #[test]
    fn a_start_root_the_system_did_not_name_is_an_error_at_every_ask_and_never_another_folder() {
        let cell = std::sync::OnceLock::new();
        let asked = std::cell::Cell::new(0_u32);
        let first = start_root_once(&cell, || {
            asked.set(asked.get() + 1);
            Err(5)
        })
        .expect_err("a failed answer is an error and not a folder");
        let later = start_root_once(&cell, || {
            asked.set(asked.get() + 1);
            Ok(PathBuf::from("C:\\Windows"))
        })
        .expect_err("the failure is kept, and a later answer does not replace it");
        assert_eq!(asked.get(), 1, "the system is asked once");
        assert_eq!(
            first.to_string(),
            later.to_string(),
            "a later ask gets the error the first ask got"
        );
        let words = first.to_string();
        assert!(
            words.contains("error 5"),
            "the error names the system's code: {words}"
        );
        assert!(
            words.contains("when none is named"),
            "the error says what cannot be known: {words}"
        );
        assert!(
            words.contains("names a folder"),
            "the error says that a start that names a folder still works: {words}"
        );
    }

    /// KR-REQ-14.32: a Windows directory gives the root of the volume it is on, whichever drive and
    /// however deep the directory is.
    #[cfg(windows)]
    #[test]
    fn a_windows_directory_gives_the_root_of_its_volume() {
        for (directory, root) in [("C:\\Windows", "C:\\"), ("D:\\WINNT\\System", "D:\\")] {
            let cell = std::sync::OnceLock::new();
            assert_eq!(
                start_root_once(&cell, || Ok(PathBuf::from(directory)))
                    .expect("a named directory gives its root"),
                PathBuf::from(root),
                "the root of {directory}"
            );
        }
    }

    /// KR-REQ-14.32: a query for the default start folder that fails gives the refusal in the
    /// words of a session that names no folder, and gives the folder again once the query works.
    #[test]
    fn a_default_start_query_that_fails_is_an_error_and_works_again_afterwards() {
        let working = default_start_directory().expect("the system names the default start");
        {
            let _failing = testing::fail_the_default_start_query();
            let refused = default_start_directory().expect_err("a failed query gives no folder");
            assert!(
                refused.to_string().contains("when none is named"),
                "the refusal says what cannot be known: {refused}"
            );
        }
        assert_eq!(
            default_start_directory().expect("the query works again"),
            working,
            "the folder is the same once the query works"
        );
    }
}
