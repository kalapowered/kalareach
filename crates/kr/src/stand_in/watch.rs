// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A small copy of a stand-in that ends the screen if the stand-in is killed. Without its server
//! the screen would go on trying to reach it, in a terminal that the shell has taken back.

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// The pipe to the copy. It acts when this closes while a screen is running.
pub struct Watch(File);

impl Watch {
    /// Makes the copy. Call it only while this process has one thread. `undo` is what puts the
    /// terminal right after a screen that was ended, and `sockets` are ours, to remove then.
    pub fn start(undo: &[u8], sockets: Vec<CString>) -> Option<Self> {
        let mut ends = [0; 2];
        // SAFETY: room for the two descriptors that the call makes.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: both are new, and each has one owner from here on.
        let (read, write) =
            unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        // The screen and the server must not hold the pipe open.
        // SAFETY: a descriptor that we own.
        if unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return None;
        }
        // SAFETY: with one thread, the copy is a whole process. It only reads, signals, writes and
        // leaves.
        match unsafe { libc::fork() } {
            -1 => None,
            0 => {
                drop(write);
                wait(read.as_raw_fd(), undo, &sockets)
            }
            _ => Some(Self(write.into())),
        }
    }

    /// We end by ourselves, and what is there to remove is removed.
    pub fn over(&self) {
        self.screen(OVER);
    }

    /// The screen that runs now, or 0 when none does.
    pub fn screen(&self, process: u32) {
        let _ = (&self.0).write_all(&process.to_ne_bytes());
    }
}

/// Said in the place of a screen's number.
const OVER: u32 = u32::MAX;

fn wait(pipe: libc::c_int, undo: &[u8], sockets: &[CString]) -> ! {
    // SAFETY: plain system calls on our own buffers, all of them safe after a fork.
    unsafe {
        // Keys and a closing terminal are the other process's to handle. This waits for it.
        for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTSTP] {
            libc::signal(signal, libc::SIG_IGN);
        }
        let mut screen = 0_i32;
        let mut told = [0; 4];
        while libc::read(pipe, told.as_mut_ptr().cast(), told.len()) == 4 {
            screen = i32::from_ne_bytes(told);
        }
        if screen.cast_unsigned() != OVER {
            // At once, before another one of this group can have made its own.
            for socket in sockets {
                libc::unlink(socket.as_ptr());
            }
        }
        if screen > 0 {
            // One that has died too left the terminal as it was. The shell has the terminal by now, so
            // no longer than it takes: the person may start something else in it.
            let mut asked = 0;
            while asked < 100 && libc::kill(screen, if asked == 0 { libc::SIGTERM } else { 0 }) == 0
            {
                libc::usleep(20_000);
                asked += 1;
            }
            if asked == 100 {
                libc::kill(screen, libc::SIGKILL);
            }
            libc::write(1, undo.as_ptr().cast(), undo.len());
        }
        libc::_exit(0)
    }
}
