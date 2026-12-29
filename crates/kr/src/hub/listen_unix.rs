// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The main process's Unix socket.

use crate::paths;
use std::io;
use tokio::net::{UnixListener, UnixStream};

pub type Stream = UnixStream;

pub struct Listener(UnixListener);

pub fn bind() -> io::Result<Listener> {
    let socket = paths::main_socket();
    // Left by a main process that was killed. The lock says that no other one runs.
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    crate::system::make_private(&socket)?;
    Ok(Listener(listener))
}

impl Listener {
    /// The next program of this person that connects.
    pub async fn accept(&mut self) -> io::Result<Stream> {
        // SAFETY: getuid has no conditions.
        let me = unsafe { libc::getuid() };
        loop {
            let (stream, _) = self.0.accept().await?;
            // The folder keeps others out already. This holds also if somebody opens it up.
            if stream.peer_cred().is_ok_and(|peer| peer.uid() == me) {
                return Ok(stream);
            }
        }
    }
}
