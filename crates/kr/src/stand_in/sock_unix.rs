// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The sockets between a program's screen, its stand-in and the main process.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub use tokio::net::UnixStream as Stream;

pub struct Listener(tokio::net::UnixListener);

impl Listener {
    /// A socket that only this person can connect to.
    pub fn bind(path: &Path) -> io::Result<Listener> {
        let _ = std::fs::remove_file(path);
        let listener = tokio::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener(listener))
    }

    /// The next connection of this person's, and the process at its other end.
    pub async fn accept(&mut self) -> io::Result<(Stream, Option<u32>)> {
        // SAFETY: getuid has no conditions.
        let me = unsafe { libc::getuid() };
        loop {
            let (stream, _) = self.0.accept().await?;
            // The folder keeps others out already. This holds also if somebody opens it up.
            let Ok(peer) = stream.peer_cred() else { continue };
            if peer.uid() == me {
                let process = peer.pid().and_then(|pid| u32::try_from(pid).ok());
                return Ok((stream, process));
            }
        }
    }
}

pub async fn connect(path: &Path) -> io::Result<Stream> {
    Stream::connect(path).await
}
