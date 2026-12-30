// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Terminal on a Mac keeps a window on the screen after its program has ended, so when the session
//! behind a window is over, the window goes too, as it does in other terminal apps.

use super::tty;
use crate::system::tools;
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
    let wait =
        "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; sleep 1; exec \"$1\" -e \"$2\"";
    let mut helper = Command::new("/bin/sh");
    helper.args(["-c", wait, &std::process::id().to_string(), tools::APPLESCRIPT, &script]);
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
