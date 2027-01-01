// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! macOS and Linux: the PTY, the socket, the processes.

mod close;
mod procs;
mod pty;
mod run;
mod socket;
mod start;

pub use procs::{Member, members, parent, program, started};
pub use run::run;
pub use socket::{forget_dead, same_user};
pub use start::start;

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The person as the system's user database has them.
pub struct User {
    pub name: OsString,
    pub home: PathBuf,
    pub shell: PathBuf,
}

pub fn user() -> Option<User> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: the structure and the buffer for its strings live until the strings are copied out.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        let got = libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        if got != 0 || found.is_null() {
            return None;
        }
        let text = |at: *const libc::c_char| {
            OsString::from_vec(std::ffi::CStr::from_ptr(at).to_bytes().to_vec())
        };
        Some(User {
            name: text(entry.pw_name),
            home: text(entry.pw_dir).into(),
            shell: text(entry.pw_shell).into(),
        })
    }
}
