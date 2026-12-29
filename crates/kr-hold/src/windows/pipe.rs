// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Named pipes that only this person can open. A pipe is named after the path that the socket has on
//! other systems, so everybody who knows that path finds it.
//!
//! All reads and writes are overlapped, because on a handle that isn't, one thread that waits to
//! read stops another from writing.

use super::sys::{check, elevated_by_choice, integrity, owned, sid_text, user_sid, wide};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

/// How long a client waits for a server that is busy with another connection.
const BUSY: Duration = Duration::from_secs(5);
const BUFFER: u32 = 64 * 1024;

/// The pipe of this socket path: "\\.\pipe\kalareach-<account>-<path>", and the number that
/// [`renumber`] gave it, if it did. The account keeps people apart, the path keeps folders apart.
pub fn name(socket: &Path) -> io::Result<String> {
    let path = std::path::absolute(socket)?.to_string_lossy().to_lowercase();
    // FNV-1a, because every version of `kr` has to come to the same name.
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    Ok(format!(r"\\.\pipe\kalareach-{}-{hash:016x}{}", user_sid()?, number(socket)?))
}

/// Gives the pipe of this path a number that only this person can read. Its name can't be known
/// before it is there, so nobody else on this computer can take it first and keep the server from
/// starting.
pub fn renumber(socket: &Path, number: &str) -> io::Result<()> {
    std::fs::write(socket.with_extension("pipe"), number)
}

/// What [`name`] ends with for a path that has a number, and nothing for the others.
pub fn number(socket: &Path) -> io::Result<String> {
    match std::fs::read_to_string(socket.with_extension("pipe")) {
        Ok(number) => Ok(format!("-{number}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// Only this person. And where somebody chose to run this program as administrator, only programs
/// that have those rights too: nothing without them can type into such a session.
///
/// A login over SSH has administrator rights without anybody choosing that. Its sessions stay
/// open to the person's other programs, or the phone would never see them.
pub struct Security {
    attributes: SECURITY_ATTRIBUTES,
}

impl Security {
    pub fn new() -> io::Result<Security> {
        let level = match integrity()? {
            "HI" | "SI" if !elevated_by_choice() => "ME",
            level => level,
        };
        let sid = user_sid()?;
        // The owner is named, or an administrator's would be the group of administrators.
        let text = wide(format!("O:{sid}D:P(A;;GA;;;{sid})S:(ML;;NWNR;;;{level})"));
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: a text that ends in NUL, and a pointer to what the call allocates.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        })?;
        let length = size_of::<SECURITY_ATTRIBUTES>() as u32;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: length,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        Ok(Security { attributes })
    }

    /// The `SECURITY_ATTRIBUTES`, valid as long as this is.
    pub fn attributes(&self) -> *const SECURITY_ATTRIBUTES {
        &self.attributes
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: allocated by the call in `new`.
        unsafe { LocalFree(self.attributes.lpSecurityDescriptor) };
    }
}

// SAFETY: the descriptor is only read once it is made.
unsafe impl Send for Security {}
unsafe impl Sync for Security {}

/// The other end of this pipe was made by this account. Somebody else can't pose as our server.
pub fn owned_by_me(pipe: &impl AsRawHandle) -> bool {
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: pointers to what the call fills in. The owner points into the descriptor.
    unsafe {
        let got = GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        );
        if got != 0 {
            return false;
        }
        let owner = sid_text(owner);
        LocalFree(descriptor);
        owner.ok().zip(user_sid().ok()).is_some_and(|(owner, me)| owner == me)
    }
}

/// An event that is set by hand, for one direction of one handle.
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no names and no pointers.
    owned(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })
}

/// One end of a connection.
pub struct Stream {
    handle: Arc<OwnedHandle>,
    reading: OwnedHandle,
    writing: OwnedHandle,
    timeout: Option<Duration>,
}

impl Stream {
    fn over(handle: Arc<OwnedHandle>) -> io::Result<Stream> {
        Ok(Stream { handle, reading: event()?, writing: event()?, timeout: None })
    }

    pub fn connect(socket: &Path) -> io::Result<Stream> {
        let name = wide(name(socket)?);
        let until = Instant::now() + BUSY;
        loop {
            // SAFETY: a name that ends in NUL. The server may only look at who we are.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            match owned(handle) {
                Ok(handle) if owned_by_me(&handle) => {
                    return Stream::over(Arc::new(handle));
                }
                Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    if Instant::now() > until {
                        return Err(e);
                    }
                    // SAFETY: the same name. It only waits.
                    unsafe { WaitNamedPipeW(name.as_ptr(), 100) };
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// A second user of the same connection, for another thread.
    pub fn try_clone(&self) -> io::Result<Stream> {
        Stream::over(self.handle.clone())
    }

    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.timeout = timeout;
        Ok(())
    }

    /// Ends every read and write that waits, in all users of this connection.
    pub fn cancel(&self) {
        // SAFETY: a handle that lives, and no particular operation.
        unsafe { CancelIoEx(self.handle.as_raw_handle(), std::ptr::null()) };
    }

    /// Waits for an operation that was started on `event`. The number of bytes it moved.
    fn finish(
        &self,
        overlapped: &mut OVERLAPPED,
        started: i32,
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let handle = self.handle.as_raw_handle();
        if started == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
            let wait = timeout
                .map_or(INFINITE, |time| time.as_millis().min(u128::from(INFINITE - 1)) as u32);
            // SAFETY: the event of this operation.
            if unsafe { WaitForSingleObject(overlapped.hEvent, wait) } != WAIT_OBJECT_0 {
                // SAFETY: this operation on this handle. The wait below sees it end, so the
                // buffers outlive it.
                unsafe { CancelIoEx(handle, overlapped) };
                let mut moved = 0;
                // SAFETY: as above.
                unsafe { GetOverlappedResult(handle, overlapped, &mut moved, 1) };
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        let mut moved = 0;
        // SAFETY: the operation that was started on this handle.
        check(unsafe { GetOverlappedResult(handle, overlapped, &mut moved, 1) })?;
        Ok(moved as usize)
    }

    fn overlapped(event: &OwnedHandle) -> OVERLAPPED {
        // SAFETY: plain data, and all zeroes is its start.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event.as_raw_handle();
        overlapped
    }
}

/// What the other side's leaving looks like.
fn left(error: &io::Error) -> bool {
    [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA, ERROR_OPERATION_ABORTED]
        .iter()
        .any(|&code| error.raw_os_error() == Some(code as i32))
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut overlapped = Stream::overlapped(&self.reading);
        let length = buffer.len().min(u32::MAX as usize) as u32;
        // SAFETY: the buffer and the structure live until `finish` has seen the end of this.
        let started = unsafe {
            ReadFile(
                self.handle.as_raw_handle(),
                buffer.as_mut_ptr(),
                length,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        };
        match self.finish(&mut overlapped, started, self.timeout) {
            Err(e) if left(&e) => Ok(0),
            read => read,
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut overlapped = Stream::overlapped(&self.writing);
        let length = buffer.len().min(u32::MAX as usize) as u32;
        // SAFETY: as for reading.
        let started = unsafe {
            WriteFile(
                self.handle.as_raw_handle(),
                buffer.as_ptr(),
                length,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        };
        match self.finish(&mut overlapped, started, None) {
            Err(e) if left(&e) => Err(io::ErrorKind::BrokenPipe.into()),
            written => written,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl crate::holder::Wire for Stream {
    fn another(&self) -> io::Result<Stream> {
        self.try_clone()
    }

    // A pipe can't be closed in one direction. The client leaves when it has read the last message.
    fn finish(&self) {}

    fn cut(&self) {
        self.cancel();
    }
}

/// Where connections come in.
pub struct Listener {
    name: Vec<u16>,
    security: Security,
    /// The instance that waits for the next client. There is always one, so that no client finds
    /// the pipe gone.
    next: OwnedHandle,
}

impl Listener {
    /// Listens for this socket path, or nothing when this account listens there already.
    pub fn bind(socket: &Path) -> io::Result<Option<Listener>> {
        let name = wide(name(socket)?);
        let security = Security::new()?;
        match instance(&name, &security, FILE_FLAG_FIRST_PIPE_INSTANCE) {
            Ok(next) => Ok(Some(Listener { name, security, next })),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                // Somebody is there already. If it is us, that is what was wanted.
                Stream::connect(socket).map(|_| None).map_err(|_| e)
            }
            Err(e) => Err(e),
        }
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        let event = event()?;
        let mut overlapped = Stream::overlapped(&event);
        // SAFETY: the structure lives until the connection is there.
        let done = unsafe { ConnectNamedPipe(self.next.as_raw_handle(), &mut overlapped) };
        if done == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                // The client came between making the instance and waiting for it.
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_IO_PENDING) => {
                    let mut moved = 0;
                    // SAFETY: the operation that was just started.
                    check(unsafe {
                        GetOverlappedResult(self.next.as_raw_handle(), &overlapped, &mut moved, 1)
                    })?;
                }
                _ => {
                    // A client that left again. Make the instance anew and go on.
                    self.next = instance(&self.name, &self.security, 0)?;
                    return Err(error);
                }
            }
        }
        let next = instance(&self.name, &self.security, 0)?;
        Stream::over(Arc::new(std::mem::replace(&mut self.next, next)))
    }
}

fn instance(name: &[u16], security: &Security, first: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a name that ends in NUL and attributes that live through the call.
    owned(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            security.attributes(),
        )
    })
}
