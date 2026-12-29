// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Closing a session: what a closed terminal window does, and then making sure.

use super::procs;
use std::thread;
use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_secs(3);

/// Hangs up every process group of the shell's session, waits, then kills what is left, except what
/// asked not to hear a hangup (`nohup`).
pub fn hang_up(shell: i32) {
    let members = procs::session(shell);
    let mut groups: Vec<i32> = members.iter().map(|process| process.group).collect();
    groups.push(shell);
    groups.sort_unstable();
    groups.dedup();
    for &group in groups.iter().filter(|&&group| group > 1) {
        // SAFETY: takes no pointer. Stopped programs have to run to hear the hangup.
        unsafe {
            libc::kill(-group, libc::SIGHUP);
            libc::kill(-group, libc::SIGCONT);
        }
    }
    let until = Instant::now() + GRACE;
    let left = loop {
        thread::sleep(Duration::from_millis(50));
        let mut left = procs::session(shell);
        left.retain(|process| process.pid == shell || !procs::ignores_hangup(process.pid));
        if left.is_empty() || Instant::now() > until {
            break left;
        }
    };
    for process in left {
        // SAFETY: takes no pointer.
        unsafe { libc::kill(process.pid, libc::SIGKILL) };
    }
}
