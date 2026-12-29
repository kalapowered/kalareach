// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Terminal on a Mac does with a window. It keeps it on the screen after its program has
//! ended, so when the session behind a window is over, the window goes too, as it does in other
//! terminal apps. And it asks before it closes one with a child that nobody has waited for.

use super::tty;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Closes this window once `kr` is gone: Terminal asks before it closes one that still runs
/// something. A window with tabs, or with anything still running in it, stays.
pub fn when_gone() {
    if std::env::var_os("TERM_PROGRAM").is_none_or(|app| app != "Apple_Terminal") {
        return;
    }
    let Some(terminal) = tty::name() else { return };
    let terminal = terminal.to_string_lossy();
    // A closed window keeps the name of its terminal and the next one takes the same, so of those
    // that are finished, the newest is this one. Ids go up with every window.
    let script = format!(
        "tell application \"Terminal\"\n\
         set newest to 0\n\
         repeat with w in windows\n\
         if (count of tabs of w) is 1 and tty of tab 1 of w is \"{terminal}\" and (count of processes of tab 1 of w) is 0 and id of w > newest then set newest to id of w\n\
         end repeat\n\
         if newest > 0 then close window id newest\n\
         end tell"
    );
    let wait = "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; sleep 1; exec /usr/bin/osascript -e \"$1\"";
    let mut helper = Command::new("/bin/sh");
    helper.args(["-c", wait, &std::process::id().to_string(), &script]);
    helper.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is safe between fork and exec. Without it the helper would go with the window.
    unsafe {
        helper.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = helper.spawn();
}

/// The first step of the lines in a start file, `kr new`, is a child of this process: the shell
/// started it and then execed into us. Only a wait takes it off Terminal's list. Call it before
/// this process starts anything, so that what is listed was all handed to us.
pub fn reap_inherited() {
    let mut children = [0 as libc::pid_t; 32];
    let size = std::mem::size_of_val(&children) as libc::c_int;
    // SAFETY: the buffer has the size given.
    unsafe { libc::proc_listchildpids(libc::getpid(), children.as_mut_ptr().cast(), size) };
    for child in children.into_iter().filter(|&child| child > 0) {
        // A thread each: a start file may have left a job that runs as long as the window.
        let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            // SAFETY: nothing else in this process waits for a child that it didn't start.
            unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) }
        });
    }
}
