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
    /// Whether the table was read whole. A table that was cut at its limit, or read in part, proves
    /// nothing of what is not on it.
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

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::BTreeMap;
    use std::io::{self, Read as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};

    use super::{Mounted, VolumeId};

    /// The kernel's table of mounts, for this process.
    const MOUNTS: &str = "/proc/self/mountinfo";
    /// The names the system gives each file system's UUID, each a link to its device.
    const BY_UUID: &str = "/dev/disk/by-uuid";
    /// More than any table of mounts holds.
    const MOUNTS_LIMIT: u64 = 4 * 1024 * 1024;

    /// One mount: the device number the kernel gives it and what it was mounted from.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Mount {
        pub(super) device: (u32, u32),
        pub(super) source: String,
    }

    /// Reads the mounts out of the text of the kernel's table.
    pub(super) fn parse_mounts(text: &str) -> Vec<Mount> {
        text.lines()
            .filter_map(|line| {
                let (before, after) = line.split_once(" - ")?;
                let (major, minor) = before.split(' ').nth(2)?.split_once(':')?;
                let source = after.split(' ').nth(1)?;
                Some(Mount {
                    device: (major.parse().ok()?, minor.parse().ok()?),
                    source: source.to_owned(),
                })
            })
            .collect()
    }

    /// The mounts of the kernel's table, and whether the table was read whole: one that reached
    /// the limit was cut, and one with a line that this module cannot read was read in part.
    fn read_mounts() -> io::Result<(Vec<Mount>, bool)> {
        let mut text = String::new();
        std::fs::File::open(MOUNTS)?
            .take(MOUNTS_LIMIT)
            .read_to_string(&mut text)?;
        let mounts = parse_mounts(&text);
        let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
        let whole = text.len() as u64 != MOUNTS_LIMIT && mounts.len() == lines;
        Ok((mounts, whole))
    }

    /// The identity of each device that a file system's UUID names, by the device's own path.
    fn by_device() -> io::Result<BTreeMap<PathBuf, VolumeId>> {
        let mut found = BTreeMap::new();
        for entry in std::fs::read_dir(BY_UUID)? {
            let entry = entry?;
            let Some(identity) = entry.file_name().to_str().and_then(VolumeId::new) else {
                continue;
            };
            if let Ok(device) = std::fs::canonicalize(entry.path()) {
                found.insert(device, identity);
            }
        }
        Ok(found)
    }

    fn unknown() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "the file system has no identity of its own to read",
        )
    }

    pub(super) fn volume_of(path: &Path) -> io::Result<VolumeId> {
        let number = std::fs::metadata(path)?.dev();
        let device = (rustix::fs::major(number), rustix::fs::minor(number));
        let (mounts, _) = read_mounts()?;
        let Some(mount) = mounts.iter().find(|mount| mount.device == device) else {
            return Err(unknown());
        };
        let backing = std::fs::canonicalize(&mount.source).map_err(|_| unknown())?;
        by_device()?.remove(&backing).ok_or_else(unknown)
    }

    pub(super) fn mounted_volumes() -> io::Result<Mounted> {
        let named = by_device()?;
        let (mounts, whole) = read_mounts()?;
        // One volume for each different device behind a mount: a device that is mounted twice (a
        // bind mount, or a file system with subvolumes) is one volume.
        let mut volumes = BTreeMap::new();
        for mount in mounts {
            if let Ok(backing) = std::fs::canonicalize(&mount.source)
                && let Some(identity) = named.get(&backing)
            {
                volumes.insert(backing, identity.clone());
            }
        }
        Ok(Mounted::new(volumes.into_values(), whole))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_line_of_the_kernels_table_gives_its_device_and_source() {
            let table = "36 35 98:7 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw\n\
                         37 36 0:30 / /tmp rw - tmpfs tmpfs rw\n\
                         not a line\n";
            assert_eq!(
                parse_mounts(table),
                vec![
                    Mount {
                        device: (98, 7),
                        source: "/dev/root".to_owned()
                    },
                    Mount {
                        device: (0, 30),
                        source: "tmpfs".to_owned()
                    },
                ]
            );
        }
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

    pub(super) fn volume_of(path: &Path) -> io::Result<VolumeId> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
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
        // SAFETY: the path is a valid C string for the whole call. The attribute list is a live
        // local of the type the call reads, and the reply is a live local of the size passed with
        // it, which the call fills and never writes past.
        let status = unsafe {
            libc::getattrlist(
                path.as_ptr(),
                (&raw mut wanted).cast(),
                (&raw mut reply).cast(),
                size_of::<Reply>(),
                0,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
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
        let local = libc::MNT_LOCAL as u32;
        let mut volumes = Vec::new();
        for mount in mounts.iter().filter(|mount| mount.f_flags & local != 0) {
            // SAFETY: the name is a terminated string inside the entry, which the call filled.
            let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) };
            if let Ok(identity) = volume_of(Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())))
            {
                volumes.push(identity);
            }
        }
        // Each mount is one volume here.
        Ok(Mounted::new(volumes, whole))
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
}
