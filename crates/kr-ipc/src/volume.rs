//! The identity of the volume a folder is on, and of the volumes mounted now.
//!
//! A device number names a volume only until the machine restarts, so a folder saved by it cannot
//! be found again afterwards. The identity read here is the one the volume carries itself: on
//! macOS its UUID, on Linux the UUID of the file system on the device behind the mount. A platform
//! or a volume that has none (a memory file system, an overlay, a network mount) answers with an
//! error, and the caller treats the identity as unknown.
//!
//! Both reads call into the file system and can wait as long as a mount that has stopped
//! answering. A caller that cannot wait runs them on a thread of its own that it may leave behind.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// The longest identity this module makes, in bytes.
const LONGEST: usize = 64;

/// The identity of a volume: the text its file system carries, in lower case.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VolumeId(String);

impl VolumeId {
    /// Makes an identity from the text a platform gives, or nothing when the text is empty, too
    /// long, holds anything but hexadecimal digits and hyphens, or is all zeros: a volume that
    /// carries no identity of its own reads as all zeros on some platforms, and an identity that
    /// every such volume shows tells one from another by nothing.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let usable = !text.is_empty()
            && text.len() <= LONGEST
            && text
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            && text
                .bytes()
                .any(|byte| byte.is_ascii_hexdigit() && byte != b'0');
        usable.then_some(Self(text))
    }

    /// The identity as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reads the identity of the volume `path` is on.
///
/// # Errors
///
/// Returns an error when the path cannot be looked at, or when the volume has no identity this
/// platform can read.
pub fn volume_of(path: &Path) -> io::Result<VolumeId> {
    platform::volume_of(path)
}

/// The volumes mounted now, as far as the platform's table of mounts told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mounted {
    /// How many different volumes show each identity: one, unless a disk was cloned.
    shown: BTreeMap<VolumeId, usize>,
    /// Whether the table was read whole. A table that was cut at its limit, or read in part (a line
    /// that could not be read, or a mount whose identity could not be read), proves nothing of what
    /// is not on it.
    whole: bool,
}

impl Mounted {
    /// The volumes `found`, one identity for each different volume, from a table that was read
    /// whole or not.
    #[must_use]
    pub fn new(found: impl IntoIterator<Item = VolumeId>, whole: bool) -> Self {
        let mut shown = BTreeMap::new();
        for identity in found {
            *shown.entry(identity).or_insert(0) += 1;
        }
        Self { shown, whole }
    }

    /// How many different volumes show the identity `volume`.
    #[must_use]
    pub fn shown(&self, volume: &str) -> usize {
        VolumeId::new(volume)
            .and_then(|identity| self.shown.get(&identity).copied())
            .unwrap_or(0)
    }

    /// Whether the table was read whole.
    #[must_use]
    pub const fn is_whole(&self) -> bool {
        self.whole
    }
}

/// Reads the identities of the volumes mounted now, as far as this platform can tell.
///
/// # Errors
///
/// Returns an error when the platform's list of mounts cannot be read.
pub fn mounted_volumes() -> io::Result<Mounted> {
    platform::mounted_volumes()
}

/// How many times a table that grows between the call that counts it and the call that fills it is
/// asked for again.
#[cfg(any(test, target_os = "macos"))]
const TABLE_ATTEMPTS: usize = 4;

/// The most places a table is asked for: more than any host mounts.
#[cfg(any(test, target_os = "macos"))]
const TABLE_ROOM_LIMIT: usize = 16 * 1024;

/// Reads a table whose size is counted by one call and filled by another, so that it can grow
/// between them. `fill(room)` returns what it holds, at most `room` entries. An answer that fills
/// every place may have been cut, so the table is asked for again with twice the room; it is read
/// whole when an answer leaves a place free. After [`TABLE_ATTEMPTS`] answers, or at
/// [`TABLE_ROOM_LIMIT`] places, the last answer is returned with `false`: it was read in part.
///
/// # Errors
///
/// Returns the error of a call that failed.
#[cfg(any(test, target_os = "macos"))]
fn read_growing<T>(
    counted: usize,
    mut fill: impl FnMut(usize) -> io::Result<Vec<T>>,
) -> io::Result<(Vec<T>, bool)> {
    let mut room = counted.saturating_add(16).min(TABLE_ROOM_LIMIT);
    let mut last = Vec::new();
    for _ in 0..TABLE_ATTEMPTS {
        last = fill(room)?;
        if last.len() < room {
            return Ok((last, true));
        }
        if room >= TABLE_ROOM_LIMIT {
            break;
        }
        room = room.saturating_mul(2).min(TABLE_ROOM_LIMIT);
    }
    Ok((last, false))
}

/// Whether the read of a mount's identity failed because the mount has none to give: the volume
/// offers no UUID (`Unsupported`), its UUID is all zeros or no UUID's text (`InvalidData`), or the
/// device is no longer there (`NotFound`). Any other error is a read that failed: the mount may be
/// a volume that the table does not show.
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
fn has_no_identity(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::Unsupported | io::ErrorKind::InvalidData
    )
}

/// Whether a mount whose flags are `flags` is a local one, where `local` is the platform's flag for
/// it. A mount that is not local (a network share, a user-space file system) can hold a call for as
/// long as its server stays silent, and a folder on one carries no identity that a later start could
/// find again: it has none, in the sense of [`has_no_identity`].
///
/// # Errors
///
/// Returns `Unsupported` for a mount that is not local.
#[cfg(any(test, target_os = "macos"))]
fn require_local(flags: u32, local: u32) -> io::Result<()> {
    if flags & local == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the volume is not a local one",
        ));
    }
    Ok(())
}

/// The reply to the macOS query for a mount's UUID, and the reader of its bytes. The query asks for
/// the returned set, which says which attributes the reply holds, for the identifier of the file
/// system that answered, and for the UUID. `getattrlist` writes them in this order, each at a
/// four-byte boundary, and leaves out an attribute that the returned set does not hold:
///
/// - bytes 0 to 3: the length of the reply. It is not read: it is 48 for the device file system
///   too, whose reply holds no UUID.
/// - bytes 4 to 23: the returned set, five words: the common, volume, directory, file and fork
///   attributes that the reply holds.
/// - bytes 24 to 31: the identifier of the file system, two words, where the common word holds
///   [`FSID_BIT`].
/// - bytes 32 to 47: the UUID, where the volume word holds [`UUID_BIT`]. It starts at byte 32 where
///   the reply holds the identifier, which the reader requires before it reads the UUID.
///
/// The words are in the byte order of the machine, as the system writes them. A call that fails
/// gives no reply: [`call_failed`] makes its error a failed read. No `libc` name is used here, so
/// that the tests of every platform compile the reader.
#[cfg(any(test, target_os = "macos"))]
mod uuid_reply {
    use std::io;

    use super::VolumeId;

    /// The size of a reply that holds everything the query asks for.
    pub(super) const SIZE: usize = 48;
    /// The bit of the identifier of the file system in the returned set's common word
    /// (`ATTR_CMN_FSID`).
    pub(super) const FSID_BIT: u32 = 0x0000_0004;
    /// The bit of the UUID in the returned set's volume word (`ATTR_VOL_UUID`).
    pub(super) const UUID_BIT: u32 = 0x0004_0000;
    /// Where the returned set's common word and its volume word start.
    const COMMON_AT: usize = 4;
    const VOLUME_AT: usize = 8;
    /// The end of the fixed part (the length and the returned set), where the identifier starts.
    const FIXED: usize = 24;
    /// Where the UUID starts, after the identifier of eight bytes.
    const UUID_AT: usize = FIXED + 8;

    /// The UUID that the bytes of `reply` hold, where `mount` is the eight bytes of the identifier
    /// of the file system that was asked.
    ///
    /// The returned set says what the reply holds. The identifier is read only where the common
    /// word holds its bit, and it must equal `mount`: a reply of another mount is a failed read,
    /// whether it holds a UUID or not. The UUID is read only where the volume word holds its bit.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported` where the returned set holds no UUID, and `InvalidData` where the UUID
    /// is all zeros: the volume has no identity to give ([`super::has_no_identity`]). Any other
    /// error is a failed read: a reply shorter than its fixed part or than its returned set says,
    /// a returned set with no identifier, or an identifier that is not `mount`'s.
    pub(super) fn read(reply: &[u8], mount: [u8; 8]) -> io::Result<VolumeId> {
        let short = || io::Error::other("the reply is shorter than its returned set says");
        let word = |at: usize| {
            reply
                .get(at..at + 4)
                .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
                .map(u32::from_ne_bytes)
                .ok_or_else(short)
        };
        if reply.len() < FIXED {
            return Err(io::Error::other("the reply is shorter than its fixed part"));
        }
        let common = word(COMMON_AT)?;
        let volume = word(VOLUME_AT)?;
        if common & FSID_BIT == 0 {
            return Err(io::Error::other(
                "the reply holds no identifier of the file system",
            ));
        }
        let identifier = reply.get(FIXED..FIXED + 8).ok_or_else(short)?;
        if identifier != mount {
            return Err(io::Error::other(
                "the reply is of another mount than the one asked for",
            ));
        }
        if volume & UUID_BIT == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the volume has no UUID to read",
            ));
        }
        let uuid = reply
            .get(UUID_AT..UUID_AT + 16)
            .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
            .ok_or_else(short)?;
        let text = uuid::Uuid::from_bytes(uuid).hyphenated().to_string();
        VolumeId::new(&text).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
    }

    /// The failed read that an error of the call is, whatever its number. The system's error stays
    /// inside it for the log, and its kind is `Other`, which [`super::has_no_identity`] does not
    /// read. A call that fails gives no reply to bind to its mount, and the name that it asked may
    /// now reach another mount (`ENOENT` is what a mount that covers a folder above the name
    /// answers), so no error of the call says that a mount has no identity: only a reply that is
    /// bound to its mount says so, where its returned set holds no UUID or its UUID is all zeros. A
    /// Mac with a local file system that refuses the call therefore reads its table in part, and an
    /// entry whose volume is absent reads "cannot check" there.
    pub(super) fn call_failed(error: io::Error) -> io::Error {
        io::Error::other(error)
    }
}

/// The identities that the reads of the mounts gave, and whether every read gave an answer: an
/// identity, or the word that the mount has none ([`has_no_identity`]). A read that failed leaves
/// the table in part, since an absence proves nothing of a table that skipped a mount.
#[cfg(any(test, target_os = "macos"))]
fn identities_of(reads: impl IntoIterator<Item = io::Result<VolumeId>>) -> (Vec<VolumeId>, bool) {
    let mut found = Vec::new();
    let mut every_read_answered = true;
    for read in reads {
        match read {
            Ok(identity) => found.push(identity),
            Err(error) if has_no_identity(&error) => {}
            Err(_) => every_read_answered = false,
        }
    }
    (found, every_read_answered)
}

/// The kernel's table of mounts as text, and which of its lines is the mount a folder is on.
#[cfg(any(test, target_os = "linux"))]
mod mountinfo {
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{VolumeId, has_no_identity};

    /// One mount: the identifier the kernel gives it, the device number the kernel gives its file
    /// system, and what it was mounted from.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Mount {
        pub(super) id: u64,
        pub(super) device: (u32, u32),
        pub(super) source: String,
    }

    /// Reads the mounts out of the text of the kernel's table.
    pub(super) fn parse_mounts(text: &str) -> Vec<Mount> {
        text.lines()
            .filter_map(|line| {
                let (before, after) = line.split_once(" - ")?;
                let mut fields = before.split(' ');
                let id = fields.next()?.parse().ok()?;
                let (major, minor) = fields.nth(1)?.split_once(':')?;
                let source = after.split(' ').nth(1)?;
                Some(Mount {
                    id,
                    device: (major.parse().ok()?, minor.parse().ok()?),
                    source: source.to_owned(),
                })
            })
            .collect()
    }

    /// The mounts in the text of the kernel's table, and whether the table was read whole: a text
    /// that reached `limit` bytes was cut, and one with a line that [`parse_mounts`] cannot read was
    /// read in part. Neither proves anything of a mount that is not on the table.
    pub(super) fn mounts_of(text: &str, limit: u64) -> (Vec<Mount>, bool) {
        let mounts = parse_mounts(text);
        let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
        let whole = (text.len() as u64) < limit && mounts.len() == lines;
        (mounts, whole)
    }

    /// The identity of each device that a file system's UUID names, by the device's own path, and
    /// whether every link was followed. `names` are the names in the system's directory of UUIDs,
    /// and `follow` gives the device that the link of a name leads to. A name that is no identity is
    /// skipped and its link is not followed. A link to a device that is gone names no volume, and a
    /// link that could not be followed for another reason may name one that is mounted, so the table
    /// is read in part.
    pub(super) fn devices_named(
        names: impl IntoIterator<Item = OsString>,
        follow: impl Fn(&OsStr) -> io::Result<PathBuf>,
    ) -> (BTreeMap<PathBuf, VolumeId>, bool) {
        let mut found = BTreeMap::new();
        let mut every_link_followed = true;
        for name in names {
            let Some(identity) = name.to_str().and_then(VolumeId::new) else {
                continue;
            };
            match follow(&name) {
                Ok(device) => {
                    found.insert(device, identity);
                }
                Err(error) if has_no_identity(&error) => {}
                Err(_) => every_link_followed = false,
            }
        }
        (found, every_link_followed)
    }

    /// The mount that a folder is on: the one whose identifier is `id`, the mount identifier that
    /// the kernel gives the folder (the first field of a line), or, where the kernel gives none,
    /// the first one whose file system has the device number `device`. A device number does not
    /// name a mount where a file system hands each of its subvolumes a number of its own that the
    /// table never shows.
    pub(super) fn find(mounts: &[Mount], id: Option<u64>, device: (u32, u32)) -> Option<&Mount> {
        match id {
            Some(id) => mounts.iter().find(|mount| mount.id == id),
            None => mounts.iter().find(|mount| mount.device == device),
        }
    }

    /// The device that a mount's file system lives on, where the mount names one. A memory file
    /// system (`tmpfs`), a network source (`server:/export`) and an overlay name no device and are
    /// never looked up as a path: such a name would resolve against the folder the daemon runs in.
    pub(super) fn backing(mount: &Mount) -> Option<&Path> {
        mount
            .source
            .starts_with("/dev/")
            .then(|| Path::new(&mount.source))
    }

    /// The volumes that the mounts show, one for each different device behind them, and whether
    /// every mount's identity was read. `named` holds the identity of each device by its own path,
    /// and `resolve` makes the path of a device out of the name a mount gives its source. A mount
    /// with no device behind it, or with a device that has no UUID, or that is no longer there,
    /// has no identity and leaves nothing out of the table. A device that could not be resolved
    /// for another reason may be a volume that the table does not show, so the table is read in
    /// part.
    pub(super) fn volumes_of(
        mounts: &[Mount],
        named: &BTreeMap<PathBuf, VolumeId>,
        resolve: impl Fn(&Path) -> io::Result<PathBuf>,
    ) -> (BTreeMap<PathBuf, VolumeId>, bool) {
        let mut volumes = BTreeMap::new();
        let mut every_mount_read = true;
        for mount in mounts {
            let Some(source) = backing(mount) else {
                continue;
            };
            match resolve(source) {
                Ok(device) => {
                    if let Some(identity) = named.get(&device) {
                        volumes.insert(device, identity.clone());
                    }
                }
                Err(error) if has_no_identity(&error) => {}
                Err(_) => every_mount_read = false,
            }
        }
        (volumes, every_mount_read)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const TABLE: &str = "36 35 98:7 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw\n\
                             37 36 0:30 / /tmp rw - tmpfs tmpfs rw\n\
                             not a line\n";

        #[test]
        fn a_line_of_the_kernels_table_gives_its_identifier_device_and_source() {
            assert_eq!(
                parse_mounts(TABLE),
                vec![
                    Mount {
                        id: 36,
                        device: (98, 7),
                        source: "/dev/root".to_owned()
                    },
                    Mount {
                        id: 37,
                        device: (0, 30),
                        source: "tmpfs".to_owned()
                    },
                ]
            );
        }

        #[test]
        fn a_mount_is_found_by_its_identifier_and_by_the_device_number_only_where_there_is_none() {
            // A file system with subvolumes: the table shows the number of the file system, and a
            // folder in a subvolume has a number of its own, which no line shows.
            let table = "40 35 0:25 / /mnt/whole rw - btrfs /dev/sdb1 rw\n\
                         41 35 0:25 /sub /mnt/sub rw - btrfs /dev/sdb1 rw\n\
                         42 35 8:1 / /boot rw - ext4 /dev/sda1 rw\n";
            let mounts = parse_mounts(table);
            let anonymous = (0, 99);
            assert_eq!(
                find(&mounts, Some(41), anonymous).map(|mount| mount.source.as_str()),
                Some("/dev/sdb1"),
                "found by its identifier though the device number matches no line"
            );
            assert_eq!(
                find(&mounts, Some(42), (0, 25)).map(|mount| mount.id),
                Some(42),
                "the identifier decides, not a device number that another line has"
            );
            assert!(
                find(&mounts, Some(77), (8, 1)).is_none(),
                "an identifier that no line has is no mount, whatever the device number"
            );
            assert!(
                find(&mounts, None, anonymous).is_none(),
                "control: with no identifier the device number is looked for, and none matches"
            );
            assert_eq!(
                find(&mounts, None, (8, 1)).map(|mount| mount.id),
                Some(42),
                "with no identifier a device number that a line shows finds it"
            );
        }

        #[test]
        fn only_a_source_that_is_a_device_is_looked_up_as_a_path() {
            let source = |text: &str| Mount {
                id: 1,
                device: (0, 1),
                source: text.to_owned(),
            };
            assert_eq!(
                backing(&source("/dev/sda1")),
                Some(Path::new("/dev/sda1")),
                "control: a device is resolved"
            );
            for named in [
                "tmpfs",
                "overlay",
                "server:/export",
                "//host/share",
                "dev/sda1",
            ] {
                assert_eq!(backing(&source(named)), None, "{named} names no device");
            }
        }

        #[test]
        fn a_mount_whose_device_cannot_be_resolved_leaves_the_table_in_part_and_one_with_no_identity_does_not()
         {
            let identity = VolumeId::new("3f2a-9c01").expect("an identity");
            let named = BTreeMap::from([(PathBuf::from("/dev/sda1"), identity.clone())]);
            let mount = |source: &str| Mount {
                id: 1,
                device: (0, 1),
                source: source.to_owned(),
            };
            // What the path of each device resolves to: itself, no node, or a refusal.
            let resolve = |path: &Path| -> io::Result<PathBuf> {
                match path.to_str() {
                    Some("/dev/gone") => Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some("/dev/refused") => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                    _ => Ok(path.to_path_buf()),
                }
            };
            // Mounts with no identity to give leave nothing out of the table: a device that is
            // mounted twice, a memory file system, a device with no UUID and a node that is gone.
            let mut mounts = vec![
                mount("/dev/sda1"),
                mount("/dev/sda1"),
                mount("tmpfs"),
                mount("/dev/plain"),
                mount("/dev/gone"),
            ];
            let (volumes, whole) = volumes_of(&mounts, &named, resolve);
            assert!(
                whole,
                "control: mounts with no identity leave the table whole"
            );
            assert_eq!(
                volumes.len(),
                1,
                "a device that is mounted twice is one volume"
            );
            assert_eq!(volumes.get(Path::new("/dev/sda1")), Some(&identity));
            mounts.push(mount("/dev/refused"));
            let (volumes, whole) = volumes_of(&mounts, &named, resolve);
            assert!(
                !whole,
                "a mount whose device could not be resolved leaves the table in part"
            );
            assert_eq!(volumes.len(), 1, "what was read stays");
        }

        #[test]
        fn a_table_text_that_reached_its_limit_or_has_a_line_that_cannot_be_read_is_not_whole() {
            let good = "36 35 98:7 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw\n\
                        \n\
                        37 36 0:30 / /tmp rw - tmpfs tmpfs rw\n";
            let size = good.len() as u64;
            let (mounts, whole) = mounts_of(good, size + 1);
            assert_eq!(mounts.len(), 2);
            assert!(
                whole,
                "control: a text below the limit with a line for each mount, and a blank one, is whole"
            );

            // The reader stops at the limit, so a text as long as the limit may have been cut.
            let (mounts, whole) = mounts_of(good, size);
            assert_eq!(mounts.len(), 2, "what was read stays");
            assert!(!whole, "a text that reached the limit was cut");

            // A line that this module cannot read is a mount that the table may not show.
            let (mounts, whole) = mounts_of(TABLE, 1 << 20);
            assert_eq!(mounts.len(), 2, "the lines that can be read stay");
            assert!(
                !whole,
                "a line that cannot be read leaves the table in part"
            );
        }

        #[test]
        fn a_link_that_cannot_be_followed_leaves_the_table_in_part_and_one_to_a_gone_device_does_not()
         {
            const FOLLOWED: &str = "3f2a-9c01";
            const GONE: &str = "7e4a-1c99";
            const REFUSED: &str = "beef-0001";
            let follow = |name: &OsStr| -> io::Result<PathBuf> {
                match name.to_str() {
                    Some(FOLLOWED) => Ok(PathBuf::from("/dev/sda1")),
                    Some(GONE) => Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some(REFUSED) => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                    other => panic!("a name that is no identity was followed: {other:?}"),
                }
            };
            let names = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();

            // A name that is no identity is skipped and never followed, and a link to a device
            // that is gone names no volume and leaves nothing out of the table.
            let (named, whole) = devices_named(names(&[FOLLOWED, GONE, "not an identity"]), follow);
            assert!(
                whole,
                "control: a gone device and a name that is no identity leave the table whole"
            );
            assert_eq!(
                named.get(Path::new("/dev/sda1")),
                VolumeId::new(FOLLOWED).as_ref(),
                "the device of a followed link is named by its identity"
            );
            assert_eq!(named.len(), 1, "the gone device names nothing");

            // A link that could not be followed for another reason may name a mounted volume.
            let (named, whole) = devices_named(names(&[FOLLOWED, REFUSED]), follow);
            assert!(
                !whole,
                "a link that could not be followed leaves the table in part"
            );
            assert_eq!(named.len(), 1, "what was read stays");
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::BTreeMap;
    use std::io::{self, Read as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};

    use super::mountinfo::{self, Mount};
    use super::{Mounted, VolumeId};

    /// The kernel's table of mounts, for this process.
    const MOUNTS: &str = "/proc/self/mountinfo";
    /// The names the system gives each file system's UUID, each a link to its device.
    const BY_UUID: &str = "/dev/disk/by-uuid";
    /// More than any table of mounts holds.
    const MOUNTS_LIMIT: u64 = 4 * 1024 * 1024;

    /// The mounts of the kernel's table, and whether the table was read whole.
    fn read_mounts() -> io::Result<(Vec<Mount>, bool)> {
        let mut text = String::new();
        std::fs::File::open(MOUNTS)?
            .take(MOUNTS_LIMIT)
            .read_to_string(&mut text)?;
        Ok(mountinfo::mounts_of(&text, MOUNTS_LIMIT))
    }

    /// The identity of each device that a file system's UUID names, by the device's own path, and
    /// whether every link was followed.
    fn by_device() -> io::Result<(BTreeMap<PathBuf, VolumeId>, bool)> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(BY_UUID)? {
            names.push(entry?.file_name());
        }
        Ok(mountinfo::devices_named(names, |name| {
            std::fs::canonicalize(Path::new(BY_UUID).join(name))
        }))
    }

    /// The path of the device that a mount names as its source.
    fn device_of(source: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(source)
    }

    fn unknown() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "the file system has no identity of its own to read",
        )
    }

    /// The identifier of the mount `path` is on, where the kernel gives one (Linux 5.8 and later):
    /// the number that begins a line of the table of mounts. A file system with subvolumes gives
    /// each its own device number, which no line of the table shows, and this names the mount all
    /// the same.
    fn mount_id_of(path: &Path) -> Option<u64> {
        let found = rustix::fs::statx(
            rustix::fs::CWD,
            path,
            rustix::fs::AtFlags::empty(),
            rustix::fs::StatxFlags::MNT_ID,
        )
        .ok()?;
        (found.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() != 0).then_some(found.stx_mnt_id)
    }

    pub(super) fn volume_of(path: &Path) -> io::Result<VolumeId> {
        let number = std::fs::metadata(path)?.dev();
        let device = (rustix::fs::major(number), rustix::fs::minor(number));
        let (mounts, _) = read_mounts()?;
        let mount = mountinfo::find(&mounts, mount_id_of(path), device).ok_or_else(unknown)?;
        let backing = mountinfo::backing(mount).ok_or_else(unknown)?;
        let backing = device_of(backing).map_err(|_| unknown())?;
        by_device()?.0.remove(&backing).ok_or_else(unknown)
    }

    pub(super) fn mounted_volumes() -> io::Result<Mounted> {
        let (named, every_link_followed) = by_device()?;
        let (mounts, whole) = read_mounts()?;
        // One volume for each different device behind a mount: a device that is mounted twice (a
        // bind mount, or a file system with subvolumes) is one volume. A mount whose device could
        // not be resolved, or a link that could not be followed, leaves the table in part.
        let (volumes, every_mount_read) = mountinfo::volumes_of(&mounts, &named, device_of);
        Ok(Mounted::new(
            volumes.into_values(),
            whole && every_link_followed && every_mount_read,
        ))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    #![expect(
        unsafe_code,
        reason = "the UUID of a volume and the list of mounts are answered by system calls that \
                  no safe interface offers"
    )]

    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    use super::uuid_reply;
    use super::{Mounted, VolumeId};

    // The reply that the reader of `uuid_reply` expects, against the system's own types.
    const _: () = {
        assert!(uuid_reply::FSID_BIT == libc::ATTR_CMN_FSID);
        assert!(uuid_reply::UUID_BIT == libc::ATTR_VOL_UUID);
        assert!(
            uuid_reply::SIZE
                == size_of::<u32>()
                    + size_of::<libc::attribute_set_t>()
                    + size_of::<libc::fsid_t>()
                    + size_of::<libc::uuid_t>()
        );
    };

    /// The bytes of a reply, aligned to the words that the system writes into them.
    #[repr(C, align(4))]
    struct Reply([u8; uuid_reply::SIZE]);

    /// The eight bytes of a file system's identifier. `libc` keeps the two words of `fsid_t`
    /// private.
    fn fsid_bytes(identifier: libc::fsid_t) -> [u8; 8] {
        // SAFETY: an `fsid_t` is two 32-bit integers with no padding, and any eight bytes are an
        // array of bytes.
        unsafe { std::mem::transmute::<libc::fsid_t, [u8; 8]>(identifier) }
    }

    /// The name that the mount of the volume `path` is on was recorded under, the flags of that
    /// mount, and the identifier of its file system, all from one `statfs` answer. The name is a
    /// recorded one, not a root at the time of the query: a mount made later can cover it, and a
    /// query by that name then reaches the other mount; a mount that went can leave a folder, and
    /// some systems answer a query at a folder below a root for the volume that holds it. The
    /// identifier tells a reply of another mount from the mount's own ([`uuid_at_root`]).
    pub(super) fn mount_point_of(path: &CStr) -> io::Result<(CString, u32, [u8; 8])> {
        // SAFETY: a `statfs` is plain integers and character arrays, for which all zeros is a
        // valid value.
        let mut found = unsafe { std::mem::zeroed::<libc::statfs>() };
        // SAFETY: the path is a valid C string for the whole call, and `found` is a live local of
        // the type the call fills and never writes past.
        let status = unsafe { libc::statfs(path.as_ptr(), &raw mut found) };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the name is a terminated string inside the entry, which the call filled.
        let root = unsafe { CStr::from_ptr(found.f_mntonname.as_ptr()) }.to_owned();
        Ok((root, found.f_flags, fsid_bytes(found.f_fsid)))
    }

    /// The flag of a mount that is local.
    const LOCAL: u32 = libc::MNT_LOCAL as u32;

    pub(super) fn volume_of(path: &Path) -> io::Result<VolumeId> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let (root, flags, mount) = mount_point_of(&path)?;
        // The table of mounts holds local mounts only, and so does a folder's own identity.
        super::require_local(flags, LOCAL)?;
        uuid_at_root(&root, mount)
    }

    /// The UUID of the volume whose root is the folder `root`, where `mount` is the eight bytes of
    /// the identifier of the file system of the mount that `root` names. One call asks for the
    /// returned set, the identifier of the file system that answers and the UUID. The reader
    /// ([`uuid_reply::read`]) takes the UUID only where the returned set holds it, and only from a
    /// reply whose identifier is `mount`: a name that another mount now covers reaches that mount,
    /// whose reply fails the binding. An error of the call is a failed read as well
    /// ([`uuid_reply::call_failed`]). The binding rests on the kernel's rule that no two mounted
    /// file systems hold one identifier at one time (a Mac whose table was read once held 17 rows,
    /// all with different identifiers), and the call does not ask for the identifier of the real
    /// device (`FSOPT_RETURN_REALDEV`).
    pub(super) fn uuid_at_root(root: &CStr, mount: [u8; 8]) -> io::Result<VolumeId> {
        let mut wanted = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_FSID,
            volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut reply = Reply([0; uuid_reply::SIZE]);
        // SAFETY: the root is a valid C string for the whole call. The attribute list is a live
        // local of the type the call reads, and the reply is a live local of the size passed with
        // it, which the call fills and never writes past.
        let status = unsafe {
            libc::getattrlist(
                root.as_ptr(),
                (&raw mut wanted).cast(),
                (&raw mut reply).cast(),
                size_of::<Reply>(),
                0,
            )
        };
        if status != 0 {
            // Every error of the call is a failed read, `ENOTSUP` and `ENOENT` too: a call that
            // fails gives no reply to bind to its mount.
            return Err(uuid_reply::call_failed(io::Error::last_os_error()));
        }
        uuid_reply::read(&reply.0, mount)
    }

    pub(super) fn mounted_volumes() -> io::Result<Mounted> {
        // SAFETY: a null buffer with a zero size asks only for the number of mounts.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        // A mount can appear between the call that counts and the call that fills, so a table that
        // fills every place it was given is asked for again with more room.
        let (mounts, whole) = super::read_growing(count, |room| {
            // SAFETY: a `statfs` is plain integers and character arrays, for which all zeros is a
            // valid value.
            let mut mounts = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; room];
            let size = libc::c_int::try_from(room * size_of::<libc::statfs>())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            // SAFETY: the buffer is a live vector of `room` entries and `size` is its size in
            // bytes, which the call fills and never writes past.
            let filled = unsafe { libc::getfsstat(mounts.as_mut_ptr(), size, libc::MNT_NOWAIT) };
            let filled = usize::try_from(filled).map_err(|_| io::Error::last_os_error())?;
            mounts.truncate(filled);
            Ok(mounts)
        })?;
        // A mount that is not local (a network share, a user-space file system) can hold a call
        // for as long as its server stays silent, and a folder on one carries no identity that a
        // later start could find again. Only the local mounts are read.
        // A mount whose read failed for another reason than having no UUID leaves the table in
        // part. Each row is read through its recorded name and bound to its own mount by the
        // identifier of the row, so of two rows at one path, or of a row that a later mount covers,
        // the one that is not on top gets a reply of the other mount, which fails the binding, or an
        // error of the call: the table is read in part. A row that gives a UUID is one volume here.
        let (volumes, every_mount_read) = super::identities_of(
            mounts
                .iter()
                .filter(|mount| super::require_local(mount.f_flags, LOCAL).is_ok())
                .map(|mount| {
                    // SAFETY: the name is a terminated string inside the entry, which the call
                    // filled.
                    let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) };
                    uuid_at_root(name, fsid_bytes(mount.f_fsid))
                }),
        );
        Ok(Mounted::new(volumes, whole && every_mount_read))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use std::io;
    use std::path::Path;

    use super::{Mounted, VolumeId};

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform gives no volume identity",
        )
    }

    pub(super) fn volume_of(_path: &Path) -> io::Result<VolumeId> {
        Err(unsupported())
    }

    pub(super) fn mounted_volumes() -> io::Result<Mounted> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::VolumeId;

    #[test]
    fn an_identity_is_hexadecimal_text_in_lower_case() {
        assert_eq!(
            VolumeId::new(" 3F2A-9C01 ").map(|id| id.as_str().to_owned()),
            Some("3f2a-9c01".to_owned())
        );
        assert!(VolumeId::new("").is_none());
        assert!(VolumeId::new("not a uuid").is_none());
        assert!(VolumeId::new(&"a".repeat(65)).is_none());
    }

    /// A folder that is not the root of its volume has the volume's identity, and the list of
    /// mounted volumes holds it. On macOS only: the folder of the temporary files is deep inside the
    /// data volume, and the query is made at the name that `statfs` gives the mount, not at the
    /// folder.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_below_the_root_of_its_volume_has_the_identity_the_list_of_mounts_holds() {
        let folder = std::env::temp_dir();
        let identity = super::volume_of(&folder).expect("the volume's identity");
        let text = identity.as_str();
        assert_eq!(text.len(), 36, "the form of a UUID: {text}");
        assert_eq!(
            text.bytes().filter(|byte| *byte == b'-').count(),
            4,
            "the form of a UUID: {text}"
        );
        let mounted = super::mounted_volumes().expect("the list of mounts");
        assert!(mounted.is_whole(), "the list was read whole");
        assert!(
            mounted.shown(text) >= 1,
            "the list of mounted volumes holds the volume of the folder"
        );
    }

    /// `volume_of` on a real folder of the job, as the case above does on macOS. A disk that carries
    /// no identity of its own (a memory file system, an overlay) answers with an error of the kind
    /// that means so, and the case says what its disk gave and stands down.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_folder_has_the_identity_the_list_of_mounts_holds_where_its_disk_gives_one() {
        let folder = std::env::temp_dir();
        match super::volume_of(&folder) {
            Ok(identity) => {
                let mounted = super::mounted_volumes().expect("the list of mounts");
                assert!(
                    mounted.shown(identity.as_str()) >= 1,
                    "the list of mounted volumes holds the volume of the folder"
                );
            }
            Err(error) => {
                assert!(
                    super::has_no_identity(&error),
                    "a disk with no identity says so by the kind of its error: {error}"
                );
                crate::testing::stand_down(&format!(
                    "the disk of {} gives no identity: {error}",
                    folder.display()
                ));
            }
        }
    }

    /// The mount of the device file system answers the query with its identifier and no UUID: its
    /// returned set holds no UUID's bit, so it has no identity to give. On macOS only: the case asks
    /// the system's own mount at `/dev`.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_mount_of_the_device_file_system_has_no_identity() {
        let error = super::volume_of(std::path::Path::new("/dev"))
            .expect_err("the device file system has no identity");
        assert!(
            super::has_no_identity(&error),
            "its answer is the answer of a volume with no identity: {error}"
        );
    }

    /// A query that reaches another mount than the one it was asked for is a failed read, not a
    /// mount with no identity. On macOS only: the root `/` is asked with the identifier of the
    /// mount at `/dev`, and, as the control, with its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_query_that_reaches_another_mount_than_its_row_is_a_failed_read() {
        let (_, _, device) = super::platform::mount_point_of(c"/dev").expect("the mount at /dev");
        let (root, _, own) = super::platform::mount_point_of(c"/").expect("the mount at /");
        assert!(
            super::platform::uuid_at_root(&root, own).is_ok(),
            "control: the root asked with its own identifier gives its UUID"
        );
        let result = super::platform::uuid_at_root(&root, device);
        assert!(
            matches!(&result, Err(error) if !super::has_no_identity(error)),
            "the root asked with the identifier of another mount is a failed read: {result:?}"
        );
    }

    /// The real call's error branch: the identity at a name that does not exist is a failed read, and
    /// the system's error for a missing name stays inside it. On macOS only: the name lies in the
    /// temporary folder, the case never makes it, writes nothing and starts no process, and asks with
    /// an identifier of zeros (no reply is read, so no identifier is compared).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_call_at_a_name_that_does_not_exist_is_a_failed_read_that_keeps_the_systems_error() {
        use std::os::unix::ffi::OsStrExt as _;

        let missing = std::env::temp_dir().join(format!(
            "kr-ipc-volume-case-{}-never-made",
            std::process::id()
        ));
        let name = std::ffi::CString::new(missing.as_os_str().as_bytes())
            .expect("a path with no zero byte");
        let error = super::platform::uuid_at_root(&name, [0; 8])
            .expect_err("a name that does not exist has no identity to read");
        assert!(
            !super::has_no_identity(&error),
            "an error of the call is a failed read, not a mount with no identity: {error:?}"
        );
        let kept = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<std::io::Error>())
            .and_then(std::io::Error::raw_os_error);
        assert_eq!(
            kept,
            Some(libc::ENOENT),
            "the system's error for a missing name stays inside the failed read: {error:?}"
        );
    }

    /// An error of the call that asks for a mount's UUID is a failed read, whatever its number: the
    /// system's error stays inside it for the log, and its kind is one that `has_no_identity` does
    /// not read, so no error of the call says that a mount has no identity. Every platform runs it,
    /// over the numbers of macOS's header (they mean other errors on the other platforms, which the
    /// function treats alike); on macOS the case checks them against `libc`.
    #[test]
    fn every_error_of_the_call_for_a_mounts_uuid_is_a_failed_read_that_keeps_the_systems_error() {
        const ENOENT: i32 = 2;
        const EIO: i32 = 5;
        const EACCES: i32 = 13;
        const EINVAL: i32 = 22;
        const ENOTSUP: i32 = 45;
        const ENOSYS: i32 = 78;
        const EOPNOTSUPP: i32 = 102;
        let numbers = [ENOENT, ENOTSUP, EOPNOTSUPP, ENOSYS, EINVAL, EIO, EACCES];
        #[cfg(target_os = "macos")]
        assert_eq!(
            numbers,
            [
                libc::ENOENT,
                libc::ENOTSUP,
                libc::EOPNOTSUPP,
                libc::ENOSYS,
                libc::EINVAL,
                libc::EIO,
                libc::EACCES
            ],
            "the numbers of the case are the ones of macOS's header"
        );
        for number in numbers {
            let result = super::uuid_reply::call_failed(std::io::Error::from_raw_os_error(number));
            assert!(
                !super::has_no_identity(&result),
                "error {number} is a failed read, not a mount with no identity: {result:?}"
            );
            let kept = result
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<std::io::Error>())
                .and_then(std::io::Error::raw_os_error);
            assert_eq!(
                kept,
                Some(number),
                "the system's error {number} stays inside the failed read"
            );
        }
    }

    /// The reader of the reply to the query for a mount's UUID: the returned set says what the
    /// reply holds, and the identifier in the reply must be the mount's own, whether the reply
    /// holds a UUID or not. Every platform runs it, over bytes that it builds.
    #[test]
    fn a_reply_gives_its_uuid_only_where_its_returned_set_holds_it_and_only_for_its_own_mount() {
        use super::uuid_reply::{FSID_BIT, SIZE, UUID_BIT};

        const MOUNT: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
        const UUID: [u8; 16] = [
            0x5c, 0x1f, 0x0a, 0x52, 0x9b, 0x1e, 0x4a, 0x77, 0x8d, 0x2f, 0x0c, 0x3d, 0x5e, 0x6f,
            0x7a, 0x81,
        ];
        // Bits of the returned set's words that the reader does not read.
        const OTHER: u32 = 0x8000_0000;
        // The reply as the system lays it out: the length (48, whatever the returned set holds),
        // the returned set (its common and volume words, then three words of zeros), the
        // identifier and the UUID.
        let reply = |common: u32, volume: u32, identifier: [u8; 8], uuid: [u8; 16]| {
            let mut bytes = u32::try_from(SIZE).expect("a size").to_ne_bytes().to_vec();
            for word in [common, volume, 0, 0, 0] {
                bytes.extend_from_slice(&word.to_ne_bytes());
            }
            bytes.extend_from_slice(&identifier);
            bytes.extend_from_slice(&uuid);
            assert_eq!(bytes.len(), SIZE, "the reply is as long as the query's");
            bytes
        };
        let read = |bytes: &[u8]| super::uuid_reply::read(bytes, MOUNT);
        let failed = |bytes: &[u8], what: &str| {
            let result = read(bytes);
            assert!(
                matches!(&result, Err(error) if !super::has_no_identity(error)),
                "{what} is a failed read: {result:?}"
            );
        };
        let no_identity = |bytes: &[u8], kind: std::io::ErrorKind, what: &str| {
            let result = read(bytes);
            assert!(
                matches!(&result, Err(error) if error.kind() == kind && super::has_no_identity(error)),
                "{what} has no identity, of the kind {kind:?}: {result:?}"
            );
        };

        let whole = reply(FSID_BIT | OTHER, UUID_BIT | OTHER, MOUNT, UUID);
        assert_eq!(
            read(&whole).expect("the UUID of its own mount").as_str(),
            "5c1f0a52-9b1e-4a77-8d2f-0c3d5e6f7a81",
            "control: a reply that holds both reads"
        );

        // The UUID's bit decides: the bytes are there, and the returned set does not hold them.
        let unsupported = std::io::ErrorKind::Unsupported;
        no_identity(
            &reply(FSID_BIT, OTHER, MOUNT, UUID),
            unsupported,
            "a reply whose returned set holds no UUID",
        );
        no_identity(
            &reply(FSID_BIT, 0, MOUNT, [0; 16]),
            unsupported,
            "a reply with no UUID and no bytes of one",
        );

        // The identifier's bit decides too, and a reply with none is of no known mount.
        failed(
            &reply(OTHER, UUID_BIT, MOUNT, UUID),
            "a reply whose returned set holds no identifier",
        );
        failed(
            &reply(0, OTHER, MOUNT, UUID),
            "a reply with no identifier and no UUID",
        );

        // The binding: an identifier that differs in either word, with or without a UUID.
        let first_word = [9, 2, 3, 4, 5, 6, 7, 8];
        let second_word = [1, 2, 3, 4, 5, 6, 7, 9];
        for other in [first_word, second_word] {
            failed(
                &reply(FSID_BIT, UUID_BIT, other, UUID),
                &format!("a reply of the mount {other:?} that holds a UUID"),
            );
            failed(
                &reply(FSID_BIT, OTHER, other, UUID),
                &format!("a reply of the mount {other:?} that holds none"),
            );
        }

        // A reply that ends before what its returned set says it holds.
        failed(&[], "an empty reply");
        failed(&whole[..23], "a reply shorter than its fixed part");
        failed(&whole[..24], "a reply that ends before its identifier");
        failed(&whole[..31], "a reply with half an identifier");
        failed(&whole[..47], "a reply with part of a UUID");
        no_identity(
            &reply(FSID_BIT, OTHER, MOUNT, UUID)[..32],
            unsupported,
            "a reply that ends after the identifier and holds no UUID",
        );

        // A UUID of all zeros is no identity, as everywhere else.
        no_identity(
            &reply(FSID_BIT, UUID_BIT, MOUNT, [0; 16]),
            std::io::ErrorKind::InvalidData,
            "a reply whose UUID is all zeros",
        );
    }

    #[test]
    fn a_mount_that_is_not_local_has_no_identity() {
        const LOCAL: u32 = 0x1000;
        assert!(
            super::require_local(0x4000 | LOCAL, LOCAL).is_ok(),
            "control: a mount with the local flag among others is local"
        );
        let error = super::require_local(0x4000, LOCAL).expect_err("a mount that is not local");
        assert!(
            super::has_no_identity(&error),
            "its answer is the answer of a volume with no identity: {error}"
        );
    }

    #[test]
    fn an_identity_of_all_zeros_is_no_identity() {
        assert!(VolumeId::new("00000000-0000-0000-0000-000000000000").is_none());
        assert!(VolumeId::new("0000-0000").is_none());
        assert!(VolumeId::new("0").is_none());
        assert!(
            VolumeId::new("00000000-0000-0000-0000-000000000001").is_some(),
            "control: an identity with one digit that is not zero is one"
        );
    }

    #[test]
    fn a_table_that_fills_every_place_is_asked_for_again_with_more_room() {
        let held = 100_usize;
        let asked = std::cell::RefCell::new(Vec::new());
        let (table, whole) = super::read_growing(10, |room| {
            asked.borrow_mut().push(room);
            Ok(vec![0_u8; room.min(held)])
        })
        .expect("a table");
        assert!(whole, "an answer that left a place free is the whole table");
        assert_eq!(table.len(), held, "the whole table, not its first part");
        assert!(
            asked.borrow().len() > 1,
            "the first room was full, so the table was asked for again"
        );
        let calls = asked.borrow().len();
        assert!(
            calls <= super::TABLE_ATTEMPTS,
            "the number of asks is bounded"
        );
    }

    #[test]
    fn a_table_that_never_leaves_a_place_free_is_asked_for_a_bounded_number_of_times_and_read_in_part()
     {
        let calls = std::cell::Cell::new(0_usize);
        let (table, whole) = super::read_growing(10, |room| {
            calls.set(calls.get() + 1);
            assert!(calls.get() <= super::TABLE_ATTEMPTS, "asked without end");
            Ok(vec![0_u8; room])
        })
        .expect("a table");
        assert!(!whole, "a table that was cut at every ask was read in part");
        assert!(!table.is_empty());
        let (control, whole) = super::read_growing(10, |_| Ok(Vec::<u8>::new())).expect("a table");
        assert!(
            whole && control.is_empty(),
            "control: an empty table is whole"
        );
    }

    #[test]
    fn a_table_counts_the_volumes_that_show_an_identity_and_says_if_it_was_whole() {
        let a = "5c1f0a52-9b1e-4a77-8d2f-0c3d5e6f7a81";
        let b = "7e4a1c99-3d08-4b26-a5f7-9c0e2d8b6a14";
        let found = |text: &str| VolumeId::new(text).expect("an identity");
        let mounted = super::Mounted::new([found(a), found(a), found(b)], false);
        assert_eq!(mounted.shown(a), 2, "two volumes show it");
        assert_eq!(mounted.shown(b), 1);
        assert_eq!(mounted.shown("0b9d3e11-7a2c-4f5e-9c10-2e8a6b4d1f03"), 0);
        assert!(!mounted.is_whole(), "a table that was cut says so");
        assert!(super::Mounted::new([found(a)], true).is_whole());
    }

    #[test]
    fn a_read_of_a_mounts_identity_that_failed_leaves_the_table_in_part_and_one_with_no_identity_does_not()
     {
        let a = "5c1f0a52-9b1e-4a77-8d2f-0c3d5e6f7a81";
        let b = "7e4a1c99-3d08-4b26-a5f7-9c0e2d8b6a14";
        let found = |text: &str| VolumeId::new(text).expect("an identity");
        let failed = |kind: std::io::ErrorKind| Err(std::io::Error::from(kind));
        // A volume that offers no UUID, one whose UUID is all zeros, and one that is no longer
        // there have no identity to give: the table stays whole.
        let (volumes, whole) = super::identities_of([
            Ok(found(a)),
            failed(std::io::ErrorKind::Unsupported),
            failed(std::io::ErrorKind::InvalidData),
            failed(std::io::ErrorKind::NotFound),
        ]);
        assert!(
            whole,
            "control: a mount with no identity leaves the table whole"
        );
        assert_eq!(volumes, vec![found(a)]);
        // A read that was refused may have been the read of a volume that the table does not show.
        let (volumes, whole) = super::identities_of([
            Ok(found(a)),
            failed(std::io::ErrorKind::PermissionDenied),
            Ok(found(b)),
        ]);
        assert!(
            !whole,
            "a mount whose identity could not be read leaves the table in part"
        );
        assert_eq!(volumes, vec![found(a), found(b)], "what was read stays");
    }
}
