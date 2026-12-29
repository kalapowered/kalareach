// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake while something runs, with the system's own tool. The tool ends by
//! itself when the main process does, so a crash never leaves the computer awake for good.

use std::process::{Child, Command, Stdio};

/// Keeps the machine awake while this is alive.
pub struct Awake {
    tool: Child,
}

impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.tool.kill();
        let _ = self.tool.wait();
    }
}

/// On mains power, and on battery only if the person asked for that: the Mac's tool sees to that
/// itself, elsewhere the caller looks with `on_battery_now`.
pub fn keep_awake(on_battery: bool) -> Option<Awake> {
    let mine = std::process::id().to_string();
    let mut tool = if cfg!(target_os = "macos") {
        let mut tool = Command::new("/usr/bin/caffeinate");
        // "-s" holds only on mains power, "-i" also on battery.
        tool.arg(if on_battery { "-is" } else { "-s" }).args(["-w", &mine]);
        tool
    } else if cfg!(target_os = "linux") {
        // Only idle sleep, as on the Mac: whoever chooses to suspend still can. A user service
        // belongs to no login session, and such a process may not block more than that anyway.
        let mut tool = Command::new("systemd-inhibit");
        tool.args(["--what=idle", "--who=KalaReach", "--mode=block"])
            .arg("--why=A command is running")
            .args(["tail", "-f", "/dev/null", "--pid", &mine]);
        tool
    } else {
        return None;
    };
    tool.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    Some(Awake { tool: tool.spawn().ok()? })
}

/// A Linux laptop that isn't plugged in.
pub fn on_battery_now() -> bool {
    let Ok(supplies) = std::fs::read_dir("/sys/class/power_supply") else { return false };
    let mut mains = false;
    let mut plugged = false;
    for supply in supplies.flatten() {
        let read = |file: &str| std::fs::read_to_string(supply.path().join(file));
        if read("type").is_ok_and(|kind| kind.trim() == "Mains") {
            mains = true;
            plugged |= read("online").is_ok_and(|online| online.trim() == "1");
        }
    }
    mains && !plugged
}
