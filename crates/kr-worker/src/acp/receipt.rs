//! The receipt of the two descriptors a launcher hands over on its connection.
//!
//! One message arrives on the connection, with one byte of data and exactly two descriptors: the
//! agent's stream, a socket, and the end of its standard error, the read end of a pipe. The receipt
//! reads the message once, under a deadline, and either answers the two descriptors it accepted or
//! refuses. A refusal hands every descriptor it took to the helper's thread, which closes them.

use std::os::fd::OwnedFd;

use tokio::net::UnixStream;
use tokio::time::Instant;

use crate::helper::Helper;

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
    /// The message did not arrive by the deadline.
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
    _socket: &UnixStream,
    _helper: &Helper,
    _deadline: Instant,
    _rights_room: usize,
) -> Result<Received, Refusal> {
    Err(Refusal::NoRoom)
}
