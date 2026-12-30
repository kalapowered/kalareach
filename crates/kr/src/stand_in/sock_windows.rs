// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The sockets between a program's screen, its stand-in and the main process. A screen can speak
//! Unix sockets on Windows too, so these are those, and they are handled like TCP streams, which work
//! the same way underneath. Only this person reaches one: the folder that it is in is theirs.

use std::io;
use std::os::windows::io::{FromRawSocket, RawSocket};
use std::path::Path;
use std::sync::Once;
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Networking::WinSock::{
    AF_UNIX, INVALID_SOCKET, SIO_AF_UNIX_GETPEERPID, SOCK_STREAM, SOCKADDR, SOCKADDR_UN, SOCKET,
    SOCKET_ERROR, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA, WSAGetLastError,
    WSAIoctl, WSASocketW, WSAStartup, accept, bind, closesocket, connect as connect_socket, listen,
};

pub type Stream = tokio::net::TcpStream;

/// A socket that listens. A thread of its own waits for connections, until this is dropped.
pub struct Listener {
    socket: SOCKET,
    accepted: mpsc::Receiver<io::Result<(std::net::TcpStream, Option<u32>)>>,
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Listener> {
        let _ = std::fs::remove_file(path);
        let (address, length) = address(path)?;
        let socket = open()?;
        // SAFETY: a socket that is ours, and an address of the length that is given.
        let bound = unsafe { bind(socket, (&raw const address).cast::<SOCKADDR>(), length) };
        // SAFETY: a socket that is ours.
        if bound == SOCKET_ERROR || unsafe { listen(socket, 8) } == SOCKET_ERROR {
            let why = last();
            close(socket);
            return Err(why);
        }
        let (sent, accepted) = mpsc::channel(8);
        let thread = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            loop {
                // SAFETY: a listening socket. Closing it, on drop, ends this call with an error.
                let next = unsafe { accept(socket, std::ptr::null_mut(), std::ptr::null_mut()) };
                let next = if next == INVALID_SOCKET { Err(last()) } else { Ok(adopt(next)) };
                // An error may be of one connection only. When it is the end, nobody takes it.
                if sent.blocking_send(next).is_err() {
                    break;
                }
            }
        });
        if let Err(why) = thread {
            close(socket);
            return Err(why);
        }
        Ok(Listener { socket, accepted })
    }

    /// The next connection, and the process at its other end.
    pub async fn accept(&mut self) -> io::Result<(Stream, Option<u32>)> {
        let next = self.accepted.recv().await;
        let (stream, process) = next.ok_or(io::ErrorKind::BrokenPipe)??;
        Ok((tokio(stream)?, process))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // First, so that the thread asks this socket's number for nothing more.
        self.accepted.close();
        close(self.socket);
    }
}

pub async fn connect(path: &Path) -> io::Result<Stream> {
    let (address, length) = address(path)?;
    let connected = tokio::task::spawn_blocking(move || {
        let socket = open()?;
        // SAFETY: a socket that is ours, and an address of the length that is given.
        let done =
            unsafe { connect_socket(socket, (&raw const address).cast::<SOCKADDR>(), length) };
        if done == SOCKET_ERROR {
            let why = last();
            close(socket);
            return Err(why);
        }
        Ok(adopt(socket).0)
    });
    tokio(connected.await.map_err(io::Error::other)??)
}

fn tokio(stream: std::net::TcpStream) -> io::Result<Stream> {
    stream.set_nonblocking(true)?;
    Stream::from_std(stream)
}

/// A connected socket as a stream of the standard library, and the process at its other end.
fn adopt(socket: SOCKET) -> (std::net::TcpStream, Option<u32>) {
    // What we start doesn't get it.
    // SAFETY: a socket is a handle, and it is ours.
    unsafe { SetHandleInformation(socket as HANDLE, HANDLE_FLAG_INHERIT, 0) };
    let mut process = 0_u32;
    let mut length = 0;
    // SAFETY: the buffer is as long as the call is told.
    let asked = unsafe {
        WSAIoctl(
            socket,
            SIO_AF_UNIX_GETPEERPID,
            std::ptr::null(),
            0,
            (&raw mut process).cast(),
            size_of::<u32>() as u32,
            &mut length,
            std::ptr::null_mut(),
            None,
        )
    };
    // SAFETY: a socket that nobody else holds.
    let stream = unsafe { std::net::TcpStream::from_raw_socket(socket as RawSocket) };
    (stream, (asked == 0 && process != 0).then_some(process))
}

fn open() -> io::Result<SOCKET> {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let mut data: WSADATA = WSADATA::default();
        // SAFETY: a pointer to what the call fills in. It is never undone, like the standard
        // library's own.
        unsafe { WSAStartup(0x0202, &mut data) };
    });
    let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
    // SAFETY: no pointer but null.
    let socket =
        unsafe { WSASocketW(i32::from(AF_UNIX), SOCK_STREAM, 0, std::ptr::null(), 0, flags) };
    if socket == INVALID_SOCKET { Err(last()) } else { Ok(socket) }
}

fn address(path: &Path) -> io::Result<(SOCKADDR_UN, i32)> {
    let mut address = SOCKADDR_UN { sun_family: AF_UNIX, ..SOCKADDR_UN::default() };
    let bytes = path.to_str().ok_or(io::ErrorKind::InvalidInput)?.as_bytes();
    // It ends with a NUL.
    if bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path is too long"));
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as i8;
    }
    Ok((address, size_of::<SOCKADDR_UN>() as i32))
}

fn last() -> io::Error {
    // SAFETY: takes nothing.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

fn close(socket: SOCKET) {
    // SAFETY: a socket that is ours, closed once.
    unsafe { closesocket(socket) };
}
