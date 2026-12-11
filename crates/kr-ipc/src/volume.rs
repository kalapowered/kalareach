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
/// device or the mount is no longer there (`NotFound`). Any other error is a read that failed: the
/// mount may be a volume that the table does not show.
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

#[cfg(target_os = "macos")]
use libc::{EINVAL, ENOTSUP};

/// The numbers of these two errors in macOS's header. Only the tests of the other platforms compile
/// [`offers_no_uuid`], and they run it over these numbers.
#[cfg(all(test, not(target_os = "macos")))]
const EINVAL: i32 = 22;
#[cfg(all(test, not(target_os = "macos")))]
const ENOTSUP: i32 = 45;

/// Whether `raw`, the number of the error that the query for a mount's UUID failed with, says that
/// the volume offers no UUID: `ENOTSUP` where the volume does not support the query, and `EINVAL`
/// where it answers no volume attribute at all, as the device file system does. The attributes the
/// query asks for are fixed and valid and its path is a mount's root, so `EINVAL` leaves only a
/// mount that went between the two calls, which has no identity to give either. Any other number,
/// or none, is a read that failed.
#[cfg(any(test, target_os = "macos"))]
fn offers_no_uuid(raw: Option<i32>) -> bool {
    matches!(raw, Some(EINVAL | ENOTSUP))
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

    use super::{Mounted, VolumeId};

    /// What `getattrlist` returns for the volume's UUID: its own length, then the sixteen bytes.
    #[repr(C)]
    struct Reply {
        length: u32,
        uuid: [u8; 16],
    }

    /// The folder that the volume `path` is on is mounted at, and the flags of that mount. The
    /// attributes of a volume are answered only for the volume's root: asked at any other path, the
    /// call fails with `EINVAL`.
    fn mount_point_of(path: &CStr) -> io::Result<(CString, u32)> {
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
        Ok((root, found.f_flags))
    }

    /// The flag of a mount that is local.
    const LOCAL: u32 = libc::MNT_LOCAL as u32;

    pub(super) fn volume_of(path: &Path) -> io::Result<VolumeId> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let (root, flags) = mount_point_of(&path)?;
        // The table of mounts holds local mounts only, and so does a folder's own identity.
        super::require_local(flags, LOCAL)?;
        uuid_at_root(&root)
    }

    /// The UUID of the volume whose root is the folder `root`.
    fn uuid_at_root(root: &CStr) -> io::Result<VolumeId> {
        let mut wanted = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: 0,
            volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut reply = Reply {
            length: 0,
            uuid: [0; 16],
        };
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
            let error = io::Error::last_os_error();
            // A volume that offers no UUID is no failed read; any other error is.
            return Err(if super::offers_no_uuid(error.raw_os_error()) {
                io::Error::new(io::ErrorKind::Unsupported, "the volume has no UUID to read")
            } else {
                error
            });
        }
        if usize::try_from(reply.length).ok() != Some(size_of::<Reply>()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the volume has no UUID to read",
            ));
        }
        let text = uuid::Uuid::from_bytes(reply.uuid).hyphenated().to_string();
        VolumeId::new(&text).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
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
        // part. Each mount is one volume here.
        let (volumes, every_mount_read) = super::identities_of(
            mounts
                .iter()
                .filter(|mount| super::require_local(mount.f_flags, LOCAL).is_ok())
                .map(|mount| {
                    // SAFETY: the name is a terminated string inside the entry, which the call
                    // filled.
                    let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) };
                    uuid_at_root(name)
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
    /// mounted volumes holds it. On macOS only: the platform answers a volume's attributes at the
    /// volume's root alone, and the folder of the temporary files is deep inside the data volume.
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

    /// The mount of the device file system answers no volume attribute, so it has no identity to
    /// give. On macOS only: the case asks the system's own mount at `/dev`.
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

    /// A volume that answers the query for its UUID with `EINVAL` (the device file system does) or
    /// `ENOTSUP` has none to read; any other error, or one with no number, is a read that failed.
    /// Every platform runs it, over the numbers of macOS's header.
    #[test]
    fn a_volume_that_answers_invalid_or_unsupported_has_no_uuid_and_any_other_error_is_a_failed_read()
     {
        const EPERM: i32 = 1;
        const ENOENT: i32 = 2;
        const EIO: i32 = 5;
        const EACCES: i32 = 13;
        const EBUSY: i32 = 16;
        for number in [super::EINVAL, super::ENOTSUP] {
            assert!(
                super::offers_no_uuid(Some(number)),
                "error {number} says the volume offers no UUID"
            );
        }
        for number in [EACCES, EPERM, EIO, EBUSY, ENOENT] {
            assert!(
                !super::offers_no_uuid(Some(number)),
                "error {number} is a failed read"
            );
        }
        assert!(
            !super::offers_no_uuid(None),
            "an error with no number is a failed read"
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
