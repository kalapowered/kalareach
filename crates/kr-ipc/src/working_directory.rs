//! The folder a process works in, as the kernel keeps it.
//!
//! One reader serves every caller, in two layers.
//!
//! * [`of_pid`] reads a process by its identifier alone and gives the numbers that name the folder
//!   (the device and the file number) and, where the platform gives one and it is text, the path.
//!   A caller that holds a bare identifier (the foreground leader of a shell, the grant check at a
//!   launch) reads here. The numbers are the answer: a path that cannot be had leaves them.
//! * [`of_process`] reads a process named by its start identity, and asks the kernel about that
//!   identity before the read and after it, as [`crate::identity::read_process`] does, so that an
//!   identifier reused meanwhile gives nothing of another process's folder.
//!
//! Neither layer waits for a mount. On Linux the numbers come from one `statx` of the process's
//! `cwd` link that asks for no synchronisation with a server, and the path is the link's own text,
//! which the kernel keeps in memory. A kernel with no `statx` gives no numbers: the older read waits
//! for a mount, so the reader answers nothing there. On macOS one `pidinfo` call gives both and reads no mount.
//!
//! The path is what the kernel names the folder by now. It can name another folder than the one
//! the numbers name (a folder removed under the process on Linux ends in ` (deleted)`; a path on
//! macOS is cut at 1023 bytes), so a caller that keeps a path checks it against the numbers.
//!
//! **The device number.** [`WorkingDirectory::device`] is in the form the platform's own `stat`
//! gives. On macOS the standard library widens the signed 32-bit number with its sign and this
//! reader does not, so two numbers are compared with [`same_device`] and never with `==`.

use std::path::PathBuf;

use kr_protocol::identity::ProcessStartIdentity;

use crate::identity::{CurrentProcess, current_process};

/// What the kernel says of the folder a process works in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkingDirectory {
    /// The number of the device the folder is on, in the platform's own form. Compare it with
    /// [`same_device`].
    pub device: u64,
    /// The folder's number on the device.
    pub file_id: u64,
    /// The path the kernel names the folder by now, where the platform gives one and it is text.
    pub path: Option<PathBuf>,
}

/// Whether two device numbers name one device. On a platform whose device number is 32 bits wide
/// (macOS), the standard library widens it with its sign and the kernel's own record is not, so the
/// numbers are compared in the 32 bits that the kernel gives; elsewhere they are compared whole.
#[must_use]
pub const fn same_device(left: u64, right: u64) -> bool {
    if cfg!(target_vendor = "apple") {
        left & 0xffff_ffff == right & 0xffff_ffff
    } else {
        left == right
    }
}

/// Reads the folder the process `pid` works in. It answers nothing where the process is gone, its
/// folder cannot be read, or the platform keeps no such record.
///
/// An identifier alone names whichever process holds the number when the read is made. Use
/// [`of_process`] where a process was recorded.
#[must_use]
pub fn of_pid(pid: u32) -> Option<WorkingDirectory> {
    platform::read(pid)
}

/// Reads the folder the recorded process works in, and nothing where it is no longer that process.
///
/// The kernel is asked about the identity before the read and after it: the answer is given only
/// where both say that the same process runs, so a process that ended and left its identifier to
/// another gives nothing, and neither does a start value that differs from the recorded one.
#[must_use]
pub fn of_process(identity: &ProcessStartIdentity) -> Option<WorkingDirectory> {
    let pid = u32::try_from(identity.pid.get()).ok()?;
    let CurrentProcess::Running(before) = current_process(identity) else {
        return None;
    };
    let found = of_pid(pid)?;
    match current_process(identity) {
        CurrentProcess::Running(after) if after == before => Some(found),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod platform {
    use std::path::Path;

    use super::WorkingDirectory;

    pub(super) fn read(pid: u32) -> Option<WorkingDirectory> {
        let link = format!("/proc/{pid}/cwd");
        let (device, file_id) = numbers(Path::new(&link))?;
        Some(WorkingDirectory {
            device,
            file_id,
            path: std::fs::read_link(&link).ok(),
        })
    }

    // The kernel's `AT_STATX_DONT_SYNC`. rustix names the flag on Linux but not on Android, where
    // it calls the C library and leaves the name out, so Android passes the kernel's value
    // (`0x4000`, in `linux/fcntl.h`) by its bits; any kernel that has `statx` takes it.
    #[cfg(target_os = "linux")]
    const STATX_DONT_SYNC: rustix::fs::AtFlags = rustix::fs::AtFlags::STATX_DONT_SYNC;
    #[cfg(target_os = "android")]
    const STATX_DONT_SYNC: rustix::fs::AtFlags = rustix::fs::AtFlags::from_bits_retain(0x4000);

    /// The device and the file number of what the link names. `statx` is asked for no round trip to
    /// a server, so a folder on a share that has stopped answering still gives its numbers from
    /// what the kernel holds.
    fn numbers(link: &Path) -> Option<(u64, u64)> {
        numbers_by(link, |link| {
            let wanted = rustix::fs::StatxFlags::TYPE | rustix::fs::StatxFlags::INO;
            rustix::fs::statx(rustix::fs::CWD, link, STATX_DONT_SYNC, wanted)
        })
    }

    /// The numbers that `ask` finds for the link. A kernel with no `statx` gives nothing: the older
    /// call, a plain read of the link's metadata, asks the server and waits for as long as a share
    /// that has stopped answering stays silent, and the callers of this read may not wait.
    fn numbers_by(
        link: &Path,
        ask: impl FnOnce(&Path) -> rustix::io::Result<rustix::fs::Statx>,
    ) -> Option<(u64, u64)> {
        match ask(link) {
            Ok(found) if found.stx_mask & rustix::fs::StatxFlags::INO.bits() != 0 => Some((
                rustix::fs::makedev(found.stx_dev_major, found.stx_dev_minor),
                found.stx_ino,
            )),
            Ok(_) | Err(_) => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::fs::MetadataExt as _;
        use std::path::Path;

        use super::{numbers, numbers_by};

        #[test]
        fn a_kernel_with_no_statx_gives_nothing_and_the_link_is_not_read() {
            // The folder is there and a plain read of it would give its numbers: only an answer of
            // nothing shows that it was not read.
            let here = Path::new("/proc/self/cwd");
            assert!(
                std::fs::metadata(here).is_ok(),
                "control: a plain read of the link finds its numbers"
            );
            assert_eq!(
                numbers_by(here, |_| Err(rustix::io::Errno::NOSYS)),
                None,
                "no statx: no numbers, and no metadata read"
            );
            assert_eq!(
                numbers_by(here, |_| Err(rustix::io::Errno::ACCESS)),
                None,
                "another refusal gives nothing either"
            );
        }

        /// Whether the kernel answers a `statx` of the link as a kernel that has no such call does.
        fn the_kernel_has_no_statx(link: &Path) -> bool {
            let answer = rustix::fs::statx(
                rustix::fs::CWD,
                link,
                rustix::fs::AtFlags::empty(),
                rustix::fs::StatxFlags::INO,
            );
            matches!(answer, Err(refusal) if refusal == rustix::io::Errno::NOSYS)
        }

        #[test]
        fn a_kernel_with_statx_gives_the_numbers_of_the_folder() {
            let here = Path::new("/proc/self/cwd");
            let metadata = std::fs::metadata(here).expect("the folder's metadata");
            let read = numbers(here);
            // A kernel with no `statx` rightly gives no numbers (the case above), so there is
            // nothing to read there and the case says so. Any other host must give them.
            if read.is_none() && the_kernel_has_no_statx(here) {
                eprintln!(
                    "not exercised: this kernel has no statx, so the reader gives no numbers"
                );
                return;
            }
            assert_eq!(
                read,
                Some((metadata.dev(), metadata.ino())),
                "control: statx gives the numbers that a plain read gives"
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;

    use super::WorkingDirectory;

    pub(super) fn read(pid: u32) -> Option<WorkingDirectory> {
        let pid = i32::try_from(pid).ok()?;
        let info: WorkingDirectories = libproc::proc_pid::pidinfo(pid, 0).ok()?;
        let stat = &info.current.vnode.stat;
        Some(WorkingDirectory {
            device: u64::from(stat.vst_dev),
            file_id: stat.vst_ino,
            path: path_of(&info.current.path),
        })
    }

    /// The path in the kernel's buffer: the bytes up to the first nought, as text. A path that is
    /// not text, or is empty, is none, and the numbers stand without it.
    fn path_of(buffer: &[u8]) -> Option<PathBuf> {
        let end = buffer.iter().position(|byte| *byte == 0)?;
        let text = std::str::from_utf8(&buffer[..end]).ok()?;
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// The kernel's `struct proc_vnodepathinfo`: the current and the root directory of a process.
    #[repr(C)]
    struct WorkingDirectories {
        current: VnodeWithPath,
        root: VnodeWithPath,
    }

    /// The kernel's `struct vnode_info_path`.
    #[repr(C)]
    struct VnodeWithPath {
        vnode: Vnode,
        path: [u8; 1024],
    }

    /// The kernel's `struct vnode_info`.
    #[repr(C)]
    struct Vnode {
        stat: libproc::net_info::VInfoStat,
        kind: i32,
        pad: i32,
        fsid: [i32; 2],
    }

    impl libproc::proc_pid::PIDInfo for WorkingDirectories {
        fn flavor() -> libproc::proc_pid::PidInfoFlavor {
            libproc::proc_pid::PidInfoFlavor::VNodePathInfo
        }
    }
}

/// No platform record of a process's working folder is read here.
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
mod platform {
    use super::WorkingDirectory;

    pub(super) const fn read(_pid: u32) -> Option<WorkingDirectory> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_device_numbers_are_the_same_where_the_platforms_form_says_so() {
        assert!(same_device(0x0801, 0x0801), "equal numbers are one device");
        assert!(
            !same_device(0x0801, 0x0802),
            "numbers that differ in the low bits are two devices"
        );
        // The number as std widens a negative 32-bit device against the number as the kernel's own
        // record gives it: one device on macOS, and no claim of the kind elsewhere.
        let widened_with_its_sign = 0xffff_ffff_8000_0001_u64;
        let as_the_kernel_gives_it = 0x8000_0001_u64;
        assert_eq!(
            same_device(widened_with_its_sign, as_the_kernel_gives_it),
            cfg!(target_vendor = "apple"),
            "the 32-bit rule holds on macOS and nowhere else"
        );
        assert!(
            !same_device(widened_with_its_sign, 0x8000_0002),
            "control: the sign widening never makes two different numbers one"
        );
    }
}
