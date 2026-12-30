// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The window's own terminal: raw mode, size, writing to it, and the signals that concern it.

use kr_wire::TermSize;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::sync::atomic::{AtomicI32, Ordering};

/// Standard input and output are both a terminal.
pub fn on_a_terminal() -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

/// The name of the terminal on standard input, such as "/dev/ttys004".
pub fn name() -> Option<OsString> {
    name_of(0)
}

/// The terminal is `/dev/tty1` or the like. The install script gives us no input, so that it is
/// found by our output.
pub fn on_the_console() -> bool {
    [0, 1, 2].into_iter().find_map(name_of).is_some_and(|name| is_console(&name))
}

fn is_console(name: &OsStr) -> bool {
    let number = name.to_str().and_then(|name| name.strip_prefix("/dev/tty"));
    number.is_some_and(|number| number.starts_with(|c: char| c.is_ascii_digit()))
}

fn name_of(fd: RawFd) -> Option<OsString> {
    let mut buffer = vec![0u8; 512];
    // SAFETY: the buffer is as long as the call is told.
    let failed = unsafe { libc::ttyname_r(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    let end = buffer.iter().position(|&byte| byte == 0)?;
    buffer.truncate(end);
    (failed == 0).then(|| OsString::from_vec(buffer))
}

/// Columns and rows, and the size in pixels.
pub fn size() -> Option<(TermSize, (u16, u16))> {
    let size = [1, 0, 2].iter().find_map(|&fd| {
        // SAFETY: a pointer to the winsize that the call fills in.
        unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            let got = libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size);
            (got == 0 && size.ws_col > 0 && size.ws_row > 0).then_some(size)
        }
    })?;
    let term = TermSize { cols: size.ws_col, rows: size.ws_row };
    Some((term, (size.ws_xpixel, size.ws_ypixel)))
}

fn attributes() -> io::Result<libc::termios> {
    // SAFETY: a pointer to the termios that the call fills in.
    unsafe {
        let mut attributes: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut attributes) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(attributes)
    }
}

/// The settings of this terminal, for the terminal of a new session.
pub fn settings() -> Option<Vec<u8>> {
    let attributes = attributes().ok()?;
    // SAFETY: termios is plain data.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(&attributes).cast::<u8>(),
            size_of::<libc::termios>(),
        )
    };
    Some(bytes.to_vec())
}

/// The terminal as it was before it was made raw.
#[derive(Clone, Copy)]
pub struct Raw {
    before: libc::termios,
}

impl Raw {
    /// Keys arrive as they are typed and output goes out as it is written.
    pub fn enter() -> io::Result<Raw> {
        let before = attributes()?;
        let mut raw = before;
        // SAFETY: pointers to a termios.
        unsafe {
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Raw { before })
    }

    pub fn leave(&self) {
        // SAFETY: a pointer to a termios.
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &self.before) };
    }
}

/// Writes to the terminal at once, past the buffer of `std`.
pub fn write(bytes: &[u8]) -> io::Result<()> {
    // SAFETY: standard output stays open: the file is never dropped.
    let mut out = ManuallyDrop::new(unsafe { File::from_raw_fd(1) });
    let mut left = bytes;
    while !left.is_empty() {
        match out.write(left) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => left = &left[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // Somebody made the terminal non-blocking. Wait until it takes more.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                poll(&mut [(1, libc::POLLOUT)]);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Reads what was typed. Nothing when the terminal is gone.
fn read(buffer: &mut [u8]) -> usize {
    // SAFETY: standard input stays open: the file is never dropped.
    let mut input = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
    loop {
        match input.read(buffer) {
            Ok(n) => return n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                poll(&mut [(0, libc::POLLIN)]);
            }
            Err(_) => return 0,
        }
    }
}

/// Waits for one of them and says which have something.
fn poll<const N: usize>(wanted: &mut [(RawFd, i16); N]) -> [bool; N] {
    let mut fds = wanted.map(|(fd, events)| libc::pollfd { fd, events, revents: 0 });
    // SAFETY: a pointer to `N` of them.
    unsafe { libc::poll(fds.as_mut_ptr(), N as libc::nfds_t, -1) };
    fds.map(|fd| fd.revents != 0)
}

static SIGNALS: AtomicI32 = AtomicI32::new(-1);

extern "C" fn note(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: `write` is safe in a signal handler, and the descriptor stays open.
    unsafe { libc::write(SIGNALS.load(Ordering::Relaxed), std::ptr::from_ref(&byte).cast(), 1) };
}

/// What happens at the terminal.
pub enum Event {
    /// This much was typed into the buffer.
    Typed(usize),
    Resized,
    /// Somebody asks the window to end, with this signal.
    Stop(libc::c_int),
    /// The terminal is gone.
    Gone,
}

pub struct Events(Signals);

/// From here on what happens at the terminal is told by [`Events::next`].
pub fn events() -> io::Result<Events> {
    signals().map(Events)
}

impl Events {
    /// Waits for the next thing. Typed bytes are put into `buffer`.
    pub fn next(&mut self, buffer: &mut [u8]) -> Event {
        loop {
            let [typed, signal] =
                poll(&mut [(0, libc::POLLIN), (self.0.0.as_raw_fd(), libc::POLLIN)]);
            if signal {
                match self.0.next() {
                    Some(libc::SIGWINCH) => return Event::Resized,
                    Some(signal) => return Event::Stop(signal),
                    None => {}
                }
            }
            if typed {
                return match read(buffer) {
                    0 => Event::Gone,
                    length => Event::Typed(length),
                };
            }
        }
    }
}

/// From here on a change of size and a request to leave arrive as bytes on a file.
fn signals() -> io::Result<Signals> {
    let mut fds = [0; 2];
    // SAFETY: two descriptors that the call fills in. The read end belongs to the file and the
    // write end stays open for the handler. The handler only writes a byte.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        SIGNALS.store(fds[1], Ordering::Relaxed);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = note as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGWINCH, libc::SIGHUP, libc::SIGTERM, libc::SIGINT, libc::SIGQUIT] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
        Ok(Signals(File::from_raw_fd(fds[0])))
    }
}

struct Signals(File);

impl Signals {
    fn next(&mut self) -> Option<libc::c_int> {
        let mut byte = [0];
        self.0.read_exact(&mut byte).ok()?;
        Some(libc::c_int::from(byte[0]))
    }
}

/// Leaves at once, without running anything else.
pub fn leave_now(code: i32) -> ! {
    // SAFETY: takes no pointer.
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_mac_s_terminals_and_a_serial_line_are_no_console() {
        let is = |name: &str| super::is_console(name.as_ref());
        assert!(is("/dev/tty1") && is("/dev/tty12"));
        assert!(!is("/dev/ttys004") && !is("/dev/ttyS0") && !is("/dev/pts/1") && !is("/dev/tty"));
    }
}
