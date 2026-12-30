// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The pseudo-terminal and the shell in it.

use crate::Start;
use crate::proto::Reads;
use kr_wire::TermSize;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub struct Pty {
    pub master: File,
    pub slave: File,
    /// Such as "/dev/ttys004".
    pub name: PathBuf,
}

pub fn open(start: &Start) -> io::Result<Pty> {
    // SAFETY: plain system calls on a descriptor that this function owns.
    let master = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_fd(fd)
    };
    let fd = master.as_raw_fd();
    check(unsafe { libc::grantpt(fd) })?;
    check(unsafe { libc::unlockpt(fd) })?;
    close_on_exec(fd)?;
    let name = name(fd)?;
    let slave =
        OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(&name)?;
    set_size(fd, start.size, start.pixels);
    settings(slave.as_raw_fd(), start.termios.as_deref());
    Ok(Pty { master, slave, name })
}

fn name(master: RawFd) -> io::Result<PathBuf> {
    // SAFETY: the holder has no other thread yet, so the static buffer is ours.
    let name = unsafe { libc::ptsname(master) };
    if name.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a C string from the system.
    let name = unsafe { std::ffi::CStr::from_ptr(name) };
    let bytes = name.to_bytes().to_vec();
    Ok(PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes)))
}

/// The settings of the window that starts the session, so that the shell finds the terminal that it
/// would have found without `kr`.
fn settings(slave: RawFd, window: Option<&[u8]>) {
    // SAFETY: termios is plain data and both calls get a pointer to one.
    unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        match window {
            Some(bytes) if bytes.len() == size_of::<libc::termios>() => {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    std::ptr::from_mut(&mut settings).cast(),
                    bytes.len(),
                );
            }
            _ => {
                if libc::tcgetattr(slave, &mut settings) != 0 {
                    return;
                }
                // Erasing a letter must erase all of its bytes.
                settings.c_iflag |= libc::IUTF8;
            }
        }
        libc::tcsetattr(slave, libc::TCSANOW, &settings);
    }
}

pub fn set_size(master: RawFd, size: TermSize, pixels: (u16, u16)) {
    let size = libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: pixels.0,
        ws_ypixel: pixels.1,
    };
    // SAFETY: a pointer to a winsize, which is what this request takes.
    unsafe { libc::ioctl(master, libc::TIOCSWINSZ as _, &size) };
}

/// The process group in front, or zero.
pub fn front(master: RawFd) -> u32 {
    // SAFETY: takes no pointer.
    let group = unsafe { libc::tcgetpgrp(master) };
    u32::try_from(group).unwrap_or(0)
}

fn line(tty: &Path) -> io::Result<File> {
    let flags = libc::O_NOCTTY | libc::O_NONBLOCK;
    OpenOptions::new().read(true).write(true).custom_flags(flags).open(tty)
}

/// How the terminal is set.
fn modes(tty: &Path) -> Option<libc::termios> {
    let line = line(tty).ok()?;
    // SAFETY: termios is plain data, and the call gets a pointer to one.
    unsafe {
        let mut now: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(line.as_raw_fd(), &mut now) == 0).then_some(now)
    }
}

/// Whether the terminal shows what is typed.
pub fn shows(tty: &Path) -> bool {
    modes(tty).is_some_and(|now| now.c_lflag & libc::ECHO != 0)
}

/// Linux passes on what was written to a terminal a moment later, so until then it would count as
/// read and could not be thrown away. A poll that finds nothing waits for it. True if a read would
/// return now.
fn arrived(line: &File) -> bool {
    let mut ready = libc::pollfd { fd: line.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one structure that lives through the call.
    unsafe { libc::poll(&mut ready, 1, 0) };
    ready.revents & libc::POLLIN != 0
}

/// How many typed bytes wait in the terminal for somebody to read them.
pub fn unread(tty: &Path) -> usize {
    // A look that fails is no proof that all was read.
    let Ok(line) = line(tty) else { return 1 };
    let readable = arrived(&line);
    let mut count: libc::c_int = 0;
    // SAFETY: a pointer to an int, which is what this request takes.
    let asked = unsafe { libc::ioctl(line.as_raw_fd(), libc::FIONREAD as _, &mut count) };
    if asked != 0 {
        return 1;
    }
    let count = usize::try_from(count).unwrap_or(0);
    // An end of input on an empty line counts as no bytes, and a read returns for it all the same:
    // left there, it would end a shell.
    if count == 0 && readable { 1 } else { count }
}

/// Whether the terminal keeps typing until a line ends. A look that fails counts as yes.
pub fn line_mode(tty: &Path) -> bool {
    modes(tty).is_none_or(|now| now.c_lflag & libc::ICANON != 0)
}

/// Whether the terminal reads like this. A look that fails says no.
pub fn reads(tty: &Path, how: Reads) -> bool {
    let Some(now) = modes(tty) else { return false };
    let (lines, shows) = (now.c_lflag & libc::ICANON != 0, now.c_lflag & libc::ECHO != 0);
    match how {
        Reads::Lines => lines && shows,
        Reads::Keys => !lines,
        Reads::Unshown => !shows,
    }
}

/// Lets a moment pass, and less once `program` ends: what it left has to be thrown away before the
/// shell behind it reads, which a quick shell does within a fraction of a millisecond.
pub fn wait(program: u32) {
    let moment = libc::timespec { tv_sec: 0, tv_nsec: 200_000 };
    if ends_within(program, &moment).is_err() {
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// Returns once the program has ended or the moment has passed. An error if it can't be watched.
#[cfg(target_os = "linux")]
fn ends_within(program: u32, moment: &libc::timespec) -> io::Result<()> {
    // SAFETY: takes no pointer.
    let process = unsafe { libc::syscall(libc::SYS_pidfd_open, program as libc::pid_t, 0) };
    if process < 0 {
        let error = io::Error::last_os_error();
        // Ended and waited for already: there is no moment to let pass.
        return if error.raw_os_error() == Some(libc::ESRCH) { Ok(()) } else { Err(error) };
    }
    // SAFETY: a descriptor that was just opened and that nothing else has.
    let process = unsafe { OwnedFd::from_raw_fd(process as RawFd) };
    let mut ready = libc::pollfd { fd: process.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one structure each that lives through the call.
    check(unsafe { libc::ppoll(&mut ready, 1, moment, std::ptr::null()) })
}

#[cfg(target_os = "macos")]
fn ends_within(program: u32, moment: &libc::timespec) -> io::Result<()> {
    // SAFETY: takes no pointer.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor that was just opened and that nothing else has.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let end = libc::kevent {
        ident: program as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // With room for an answer, a program that is gone already is told at once.
    let mut told = end;
    // SAFETY: one change and room for one event, which live through the call.
    let events = unsafe { libc::kevent(queue.as_raw_fd(), &end, 1, &mut told, 1, moment) };
    check(events)?;
    let (flags, error) = (told.flags, told.data);
    // Anything else that stands in the way would come back at once, over and over.
    if events > 0 && flags & libc::EV_ERROR != 0 && error != libc::ESRCH as isize {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn ends_within(_program: u32, _moment: &libc::timespec) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Throws away what waits there.
pub fn drop_unread(tty: &Path) {
    if let Ok(line) = line(tty) {
        arrived(&line);
        // SAFETY: takes no pointer.
        unsafe { libc::tcflush(line.as_raw_fd(), libc::TCIFLUSH) };
    }
}

/// Starts the shell as the leader of a session of its own, with the terminal as its own.
pub fn shell(start: &Start, pty: &Pty) -> io::Result<Child> {
    let mut name = start.shell.file_name().unwrap_or(start.shell.as_os_str()).to_os_string();
    if start.login {
        let mut dashed = std::ffi::OsString::from("-");
        dashed.push(name);
        name = dashed;
    }
    let ours = |key: &std::ffi::OsStr| key == "KR_SESSION" || key == "KR_TTY";
    let mut command = Command::new(&start.shell);
    command
        .arg0(name)
        .args(&start.args)
        .env_clear()
        .envs(start.env.iter().filter(|(key, _)| !ours(key)).map(|(key, value)| (key, value)))
        .env("KR_SESSION", &start.session)
        .env("KR_TTY", &pty.name)
        .stdin(Stdio::from(pty.slave.try_clone()?))
        .stdout(Stdio::from(pty.slave.try_clone()?))
        .stderr(Stdio::from(pty.slave.try_clone()?));
    // The folder may be gone or closed to us. A shell in the wrong folder beats no shell.
    let home = start.var("HOME").map(PathBuf::from);
    let folders = [Some(start.folder.clone()), home, Some(PathBuf::from("/"))];
    let folder = folders.into_iter().flatten().find(|folder| folder.is_dir());
    if let Some(folder) = folder {
        // A shell names its folder by PWD where that leads there, and else by where the folder
        // really is: a Mac's /tmp would be listed as /private/tmp once its shell started again.
        if start.var("PWD").is_none() {
            command.env("PWD", &folder);
        }
        command.current_dir(folder);
    }
    // SAFETY: only calls that are safe between fork and exec.
    unsafe {
        command.pre_exec(|| {
            // Whoever started the holder may ignore signals, and ignored ones survive exec.
            for signal in 1..32 {
                libc::signal(signal, libc::SIG_DFL);
            }
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

pub fn close_on_exec(fd: RawFd) -> io::Result<()> {
    // SAFETY: takes no pointer.
    check(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) })
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
