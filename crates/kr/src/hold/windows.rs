// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Named pipes, in place of the holder's Unix socket.

use crate::paths;
use kr_hold::windows::pipe;
use std::io;
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

pub type Stream = NamedPipeClient;

pub async fn connect(session: &str) -> io::Result<Stream> {
    let name = pipe::name(&paths::session_socket(session))?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match ClientOptions::new().open(&name) {
            // Somebody else could have made a pipe under our name.
            Ok(stream) if pipe::owned_by_me(&stream) => return Ok(stream),
            Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < until =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    }
}
