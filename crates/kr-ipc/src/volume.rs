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

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// The longest identity this module makes, in bytes.
const LONGEST: usize = 64;

/// The identity of a volume: the text its file system carries, in lower case.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VolumeId(String);

impl VolumeId {
    /// Makes an identity from the text a platform gives, or nothing when the text is empty, too
    /// long, or holds anything but hexadecimal digits and hyphens.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let usable = !text.is_empty()
            && text.len() <= LONGEST
            && text
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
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

/// Reads the identities of the volumes mounted now, as far as this platform can tell.
///
/// # Errors
///
/// Returns an error when the platform's list of mounts cannot be read.
pub fn mounted_volumes() -> io::Result<BTreeSet<VolumeId>> {
    platform::mounted_volumes()
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{self, Read as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};

    use super::VolumeId;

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

    fn read_mounts() -> io::Result<Vec<Mount>> {
        let mut text = String::new();
        std::fs::File::open(MOUNTS)?
            .take(MOUNTS_LIMIT)
            .read_to_string(&mut text)?;
        Ok(parse_mounts(&text))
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
        let mounts = read_mounts()?;
        let Some(mount) = mounts.iter().find(|mount| mount.device == device) else {
            return Err(unknown());
        };
        let backing = std::fs::canonicalize(&mount.source).map_err(|_| unknown())?;
        by_device()?.remove(&backing).ok_or_else(unknown)
    }

    pub(super) fn mounted_volumes() -> io::Result<BTreeSet<VolumeId>> {
        let named = by_device()?;
        let mut mounted = BTreeSet::new();
        for mount in read_mounts()? {
            if let Ok(backing) = std::fs::canonicalize(&mount.source)
                && let Some(identity) = named.get(&backing)
            {
                mounted.insert(identity.clone());
            }
        }
        Ok(mounted)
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

    use std::collections::BTreeSet;
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    use super::VolumeId;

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

    pub(super) fn mounted_volumes() -> io::Result<BTreeSet<VolumeId>> {
        // SAFETY: a null buffer with a zero size asks only for the number of mounts.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        // SAFETY: a `statfs` is plain integers and character arrays, for which all zeros is a
        // valid value.
        let mut mounts = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; count];
        let size = libc::c_int::try_from(count * size_of::<libc::statfs>())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        // SAFETY: the buffer is a live vector of `count` entries and `size` is its size in bytes,
        // which the call fills and never writes past.
        let filled = unsafe { libc::getfsstat(mounts.as_mut_ptr(), size, libc::MNT_NOWAIT) };
        let filled = usize::try_from(filled).map_err(|_| io::Error::last_os_error())?;
        let mut volumes = BTreeSet::new();
        for mount in mounts.iter().take(filled) {
            // SAFETY: the name is a terminated string inside the entry, which the call filled.
            let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) };
            if let Ok(identity) = volume_of(Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())))
            {
                volumes.insert(identity);
            }
        }
        Ok(volumes)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use std::collections::BTreeSet;
    use std::io;
    use std::path::Path;

    use super::VolumeId;

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform gives no volume identity",
        )
    }

    pub(super) fn volume_of(_path: &Path) -> io::Result<VolumeId> {
        Err(unsupported())
    }

    pub(super) fn mounted_volumes() -> io::Result<BTreeSet<VolumeId>> {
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
}
