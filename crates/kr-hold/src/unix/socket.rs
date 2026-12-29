// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder's socket: in a folder that only this person can open, and checked for the caller's
//! user as well.

use crate::holder::Wire;
use std::fs::{DirBuilder, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Listens there, or nothing when a holder listens there already.
pub fn listen(path: &Path) -> io::Result<Option<UnixListener>> {
    let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if let Some(above) = folder.parent() {
        private(above)?;
    }
    private(folder)?;
    // Two starts with the same id must not both find the place free.
    let lock = File::open(folder)?;
    // SAFETY: takes no pointer.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    match UnixStream::connect(path) {
        Ok(_) => return Ok(None),
        // What a holder that was killed leaves behind.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Some(listener))
}

/// Makes the folder if it isn't there and makes sure that only this person can open it.
fn private(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let found = std::fs::metadata(folder)?;
    // SAFETY: takes no pointer.
    if found.uid() != unsafe { libc::geteuid() } {
        let why = format!("{} belongs to somebody else", folder.display());
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    if found.mode() & 0o077 != 0 {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Keeps little on its way to a connection. The system wakes a writer only when most of that is
/// taken, and how long a write is stuck is how a window that draws slowly is told from one that
/// stands still.
pub fn keep_little(stream: &UnixStream) {
    let bytes: libc::c_int = 16 * 1024;
    let size = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: a pointer to the number and its size.
    unsafe {
        let value = std::ptr::from_ref(&bytes).cast();
        libc::setsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, value, size);
    }
}

/// The caller runs as the same user as this process.
pub fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: takes no pointer.
    peer(stream).is_some_and(|uid| uid == unsafe { libc::geteuid() })
}

#[cfg(target_os = "linux")]
fn peer(stream: &UnixStream) -> Option<libc::uid_t> {
    // SAFETY: the structure is plain data and the call gets its size.
    unsafe {
        let mut who: libc::ucred = std::mem::zeroed();
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        let got = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut who).cast(),
            &mut len,
        );
        (got == 0).then_some(who.uid)
    }
}

#[cfg(not(target_os = "linux"))]
fn peer(stream: &UnixStream) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: two pointers to the two values that the call fills in.
    let got = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    (got == 0).then_some(uid)
}

impl Wire for UnixStream {
    fn another(&self) -> io::Result<UnixStream> {
        self.try_clone()
    }

    fn finish(&self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }

    fn cut(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}
