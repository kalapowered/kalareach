// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The main process's named pipe. Who may open it is part of the pipe.

use crate::paths;
use kr_hold::windows::pipe;
use std::io;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

pub type Stream = NamedPipeServer;

pub struct Listener {
    name: String,
    security: pipe::Security,
    /// The instance that waits for the next client. There is always one.
    next: NamedPipeServer,
}

pub fn bind() -> io::Result<Listener> {
    let name = pipe::name(&paths::main_socket())?;
    let security = pipe::Security::new()?;
    // Fails when somebody else has the name, who would get what is meant for us.
    let next = instance(&name, &security, true)?;
    Ok(Listener { name, security, next })
}

fn instance(name: &str, security: &pipe::Security, first: bool) -> io::Result<NamedPipeServer> {
    let attributes = security.attributes().cast_mut().cast();
    // SAFETY: attributes that live through the call, which only reads them.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, attributes)
    }
}

impl Listener {
    /// The next program of this person that connects.
    pub async fn accept(&mut self) -> io::Result<Stream> {
        if let Err(error) = self.next.connect().await {
            // A client that left at once can spoil the instance.
            self.next = instance(&self.name, &self.security, false)?;
            return Err(error);
        }
        let next = instance(&self.name, &self.security, false)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}
