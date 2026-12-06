//! The receipt of the two descriptors a launcher hands over on its connection.
//!
//! One message arrives on the connection, with one byte of data and exactly two descriptors: the
//! agent's stream, a socket, and the end of its standard error, the read end of a pipe. The receipt
//! reads the message once, under a deadline, and either answers the two descriptors it accepted or
//! refuses. A refusal hands every descriptor it took to the helper's thread, which closes them.

use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;

use rustix::fs::{FileType, OFlags, fcntl_getfl, fstat};
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SocketType,
    getsockname, recvmsg, sockopt,
};
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::time::{Instant, timeout_at};

use crate::helper::Helper;
use crate::inheriting::inheriting_by_async;

/// How the kernel marks the descriptors of a message: close-on-exec at the moment of receipt, where
/// the platform has the flag.
#[cfg(target_os = "linux")]
const RECEIVE_FLAGS: RecvFlags = RecvFlags::CMSG_CLOEXEC;
#[cfg(not(target_os = "linux"))]
const RECEIVE_FLAGS: RecvFlags = RecvFlags::empty();

/// How many descriptors the receipt's control buffer holds.
///
/// It is more than one message carries on either supported platform, so a sender cannot make the
/// kernel cut a message short.
pub const RIGHTS_ROOM: usize = 1024;

/// The two descriptors a hand-over carried, checked: the agent's stream and the read end of the
/// pipe its standard error writes to.
#[derive(Debug)]
pub struct Received {
    socket: OwnedFd,
    pipe: OwnedFd,
}

impl Received {
    /// Takes the stream and the pipe's read end, in that order.
    #[must_use]
    pub fn into_parts(self) -> (OwnedFd, OwnedFd) {
        (self.socket, self.pipe)
    }
}

/// Why the receipt took nothing from a message.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The helper had no room, or no thread could be started for it. Nothing was read.
    NoRoom,
    /// The message did not arrive by the deadline, or was not yet read when the deadline came, or
    /// the start lock was not taken by then. A message that is there too late is left on the
    /// connection.
    Deadline,
    /// The connection ended before the message arrived.
    Closed,
    /// The kernel refused the read.
    Failed(rustix::io::Errno),
    /// The message carried another number of descriptors than two.
    Count,
    /// A descriptor was not of the kind expected in its place.
    Kind,
    /// The kernel cut the message's control data short.
    Truncated,
}

/// Receives the hand-over from `socket`, and answers the two descriptors it carried.
///
/// `rights_room` is how many descriptors the control buffer holds; the product passes
/// [`RIGHTS_ROOM`].
///
/// # Errors
///
/// Returns the [`Refusal`] that names why no descriptor was accepted. Every descriptor taken from
/// a refused message is closed by the helper's thread.
pub async fn receive(
    socket: &UnixStream,
    helper: &Helper,
    deadline: Instant,
    rights_room: usize,
) -> Result<Received, Refusal> {
    // The room comes first: a helper with none has nothing to close what the message carries, so
    // nothing is read. A reservation that is dropped without a disposal gives its room back.
    let reservation = helper.reserve().map_err(|_| Refusal::NoRoom)?;
    let message = loop {
        match timeout_at(deadline, socket.readable()).await {
            Err(_) => return Err(Refusal::Deadline),
            Ok(Err(error)) => return Err(failed(&error)),
            Ok(Ok(())) => {}
        }
        // The timer polls the wait first, so a socket that is readable passes it after the
        // deadline: the clock is read again before each read, and a message that is there too late
        // is left on the connection.
        if Instant::now() >= deadline {
            return Err(Refusal::Deadline);
        }
        // The start lock is taken for the one read and let go of as soon as it returns, with
        // nothing awaited in between. If it is not taken by the deadline nothing was read.
        let guard = inheriting_by_async(deadline)
            .await
            .map_err(|_| Refusal::Deadline)?;
        let read = socket.try_io(Interest::READABLE, || take(socket, rights_room));
        drop(guard);
        match read {
            Ok(message) => break message,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(failed(&error)),
        }
    };
    // No wait stands between the read and the end of this function, so a message's descriptors are
    // always handed to the helper's thread or answered.
    let taken = message.map_err(Refusal::Failed)?;
    if taken.bytes == 0 && taken.descriptors.is_empty() {
        return Err(Refusal::Closed);
    }
    match judge(taken) {
        Ok(received) => {
            drop(reservation);
            Ok(received)
        }
        Err((refusal, descriptors)) => {
            reservation.dispose(Box::new(descriptors));
            Err(refusal)
        }
    }
}

/// What one read of the connection took.
struct Taken {
    bytes: usize,
    flags: ReturnFlags,
    descriptors: Vec<OwnedFd>,
    /// Whether every descriptor is marked close-on-exec.
    marked: Result<(), Errno>,
}

/// Reads one message and takes every descriptor it carries, whatever the buffer holds.
///
/// A read that would block answers `WouldBlock`, so the caller waits for the socket again.
fn take(socket: &UnixStream, rights_room: usize) -> io::Result<Result<Taken, Errno>> {
    let mut space = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(rights_room))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut data = [0_u8; 1];
    let message = loop {
        match recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut data)],
            &mut control,
            RECEIVE_FLAGS,
        ) {
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => return Err(io::ErrorKind::WouldBlock.into()),
            Err(errno) => return Ok(Err(errno)),
            Ok(message) => break message,
        }
    };
    let mut descriptors = Vec::new();
    for part in control.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = part {
            descriptors.extend(received);
        }
    }
    #[cfg(feature = "testing")]
    seam::held_after_the_read();
    // Where the receive flag is not available, each descriptor is marked here, in the same call
    // that took the message and before anything else can fork.
    #[cfg(target_os = "linux")]
    let marked = Ok(());
    #[cfg(not(target_os = "linux"))]
    let marked = descriptors.iter().try_for_each(|descriptor| {
        rustix::io::fcntl_setfd(descriptor, rustix::io::FdFlags::CLOEXEC)
    });
    Ok(Ok(Taken {
        bytes: message.bytes,
        flags: message.flags,
        descriptors,
        marked,
    }))
}

/// Where a harness holds the receipt still, after the read and before the last of the descriptors
/// is marked close-on-exec.
#[cfg(feature = "testing")]
pub(crate) mod seam {
    use std::sync::{Arc, Mutex, PoisonError};

    use crate::testing::Pause;

    static ARMED: Mutex<Option<Arc<Pause>>> = Mutex::new(None);

    /// The receipt's pause, until this is dropped.
    #[derive(Debug)]
    pub struct Armed {
        _private: (),
    }

    impl Drop for Armed {
        fn drop(&mut self) {
            *ARMED.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    /// Holds the receipt at `pause` while it reads.
    pub fn arm(pause: Arc<Pause>) -> Armed {
        *ARMED.lock().unwrap_or_else(PoisonError::into_inner) = Some(pause);
        Armed { _private: () }
    }

    /// Called by the receipt inside its one read, after it and before the last mark.
    pub(super) fn held_after_the_read() {
        let armed = ARMED.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(pause) = armed {
            pause.hold();
        }
    }
}

/// Decides whether what the message carried is the hand-over. A refusal answers the descriptors it
/// took, for the helper's thread to close.
fn judge(taken: Taken) -> Result<Received, (Refusal, Vec<OwnedFd>)> {
    let Taken {
        flags,
        descriptors,
        marked,
        ..
    } = taken;
    if let Err(errno) = marked {
        return Err((Refusal::Failed(errno), descriptors));
    }
    if flags.contains(ReturnFlags::CTRUNC) {
        return Err((Refusal::Truncated, descriptors));
    }
    let [socket, pipe] = <[OwnedFd; 2]>::try_from(descriptors)
        .map_err(|descriptors| (Refusal::Count, descriptors))?;
    if is_stream_socket(&socket) && is_read_end_of_pipe(&pipe) {
        Ok(Received { socket, pipe })
    } else {
        Err((Refusal::Kind, vec![socket, pipe]))
    }
}

/// Whether `descriptor` is a stream socket of the Unix family.
fn is_stream_socket(descriptor: &OwnedFd) -> bool {
    fstat(descriptor).is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Socket)
        && getsockname(descriptor)
            .is_ok_and(|address| address.address_family() == AddressFamily::UNIX)
        && sockopt::socket_type(descriptor).is_ok_and(|kind| kind == SocketType::STREAM)
}

/// Whether `descriptor` is a pipe opened for reading only.
fn is_read_end_of_pipe(descriptor: &OwnedFd) -> bool {
    fstat(descriptor).is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Fifo)
        && fcntl_getfl(descriptor).is_ok_and(|flags| flags & OFlags::RWMODE == OFlags::RDONLY)
}

/// The refusal for an error the kernel gave while this call waited or read.
fn failed(error: &io::Error) -> Refusal {
    Refusal::Failed(Errno::from_io_error(error).unwrap_or(Errno::IO))
}
