// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder's socket: in a folder that only this person can open, and checked for the caller's
//! user as well. For as long as the holder lives it also has a lock, which another computer with the
//! same home folder can see.

use crate::holder::Wire;
use std::fs::{DirBuilder, File, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// Listens there, or nothing when a holder listens there already. The file is the lock, to be kept
/// for as long as the holder lives.
pub fn listen(path: &Path) -> io::Result<Option<(UnixListener, File)>> {
    let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if let Some(above) = folder.parent() {
        private(above)?;
    }
    private(folder)?;
    let _turn = turn(folder)?;
    let left = match UnixStream::connect(path) {
        Ok(_) => return Ok(None),
        // What a holder that was killed leaves behind.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let lock = lock_of(path);
    lock.parent().map_or(Ok(()), private)?;
    let mut options = File::options();
    let held = options.create(true).truncate(false).read(true).write(true).mode(0o600);
    let held = held.open(lock)?;
    match held.try_lock() {
        Ok(()) => {}
        // On a drive without locks a new session does without. It takes nobody's place there.
        Err(TryLockError::Error(_)) if !left => {}
        Err(_) => {
            let why = "that session may run on another computer with this home folder";
            return Err(io::Error::other(why));
        }
    }
    if left {
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Some((listener, held)))
}

/// Removes the socket of a holder that ends. The lock goes first: found without a socket, it would
/// keep a new holder from the place.
pub fn remove(path: &Path) {
    let _ = std::fs::remove_file(lock_of(path));
    let _ = std::fs::remove_file(path);
}

/// Removes a socket that nothing answers on, because its holder was killed. One that answers only on
/// another computer with the same home folder stays: without it that holder would end its session.
pub fn forget_dead(path: &Path) {
    let Some(Ok(_turn)) = path.parent().map(turn) else { return };
    let refuses = UnixStream::connect(path)
        .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused);
    if !refuses {
        return;
    }
    let held = File::options().read(true).write(true).open(lock_of(path));
    let dead = match &held {
        // Where the lock can't be had, also because the drive has none, the holder may be alive.
        Ok(held) => held.try_lock().is_ok(),
        // Holders from before 30 December 2026 have no such file.
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    };
    // The lock goes last, so that nobody takes the place in between.
    if dead {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(lock_of(path));
    }
}

/// `run/held/<session>` for `run/s/<session>`, where only sessions are.
fn lock_of(socket: &Path) -> PathBuf {
    let folder = socket.parent().unwrap_or(socket).with_file_name("held");
    folder.join(socket.file_name().unwrap_or_default())
}

/// Held while somebody here looks at a socket and then makes or removes it, so that two starts with
/// the same id don't both find the place free.
fn turn(folder: &Path) -> io::Result<File> {
    let lock = File::open(folder)?;
    // SAFETY: takes no pointer.
    match unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } {
        0 => Ok(lock),
        _ => Err(io::Error::last_os_error()),
    }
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

/// The caller runs as the same user as this process. A Mac still knows that of one that has closed
/// its end already, though not which process it was.
pub fn same_user(stream: &impl AsRawFd) -> bool {
    // SAFETY: takes no pointer.
    peer(stream).is_some_and(|uid| uid == unsafe { libc::geteuid() })
}

#[cfg(target_os = "linux")]
fn peer(stream: &impl AsRawFd) -> Option<libc::uid_t> {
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
fn peer(stream: &impl AsRawFd) -> Option<libc::uid_t> {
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
