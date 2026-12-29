// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake so that a phone can reach it, with the system's own tool. The tool
//! ends by itself when the main process does, so a crash never leaves the computer awake for good.

use std::process::{Child, Command, Stdio};

/// Keeps the machine awake while this is alive.
pub struct Awake {
    tool: Child,
}

impl Awake {
    /// Whether the system still holds to it: a tool that isn't let in ends at once.
    pub fn holds(&mut self) -> bool {
        matches!(self.tool.try_wait(), Ok(None))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // What Linux's tool waits for ends when its input does.
        drop(self.tool.stdin.take());
        let _ = self.tool.kill();
        let _ = self.tool.wait();
    }
}

/// The caller looks with `on_battery_now` whether that is wanted. The Mac's tool sees to it too,
/// so that unplugging it takes effect at once.
pub fn keep_awake(on_battery: bool) -> Option<Awake> {
    let mine = std::process::id().to_string();
    let mut tool = if cfg!(target_os = "macos") {
        let mut tool = Command::new("/usr/bin/caffeinate");
        tool.stdin(Stdio::null());
        // "-s" holds only on mains power, "-i" also on battery.
        tool.arg(if on_battery { "-is" } else { "-s" }).args(["-w", &mine]);
        tool
    } else if cfg!(target_os = "linux") {
        // Only idle sleep, as on the Mac: whoever chooses to suspend still can. A user service
        // belongs to no login session, and such a process may not block more than that anyway.
        let mut tool = Command::new("systemd-inhibit");
        // It holds for as long as "cat" runs, and that is until we close its input or are gone.
        tool.args(["--what=idle", "--who=KalaReach", "--mode=block"])
            .args(["--why=So that your phone can reach this computer", "cat"])
            .stdin(Stdio::piped());
        tool
    } else {
        return None;
    };
    tool.stdout(Stdio::null()).stderr(Stdio::null());
    Some(Awake { tool: tool.spawn().ok()? })
}

/// A laptop that isn't plugged in.
pub fn on_battery_now() -> bool {
    if cfg!(target_os = "macos") {
        let said = Command::new("/usr/bin/pmset").args(["-g", "ps"]).output();
        let battery = |said: &[u8]| String::from_utf8_lossy(said).contains("'Battery Power'");
        return said.is_ok_and(|said| battery(&said.stdout));
    }
    let Ok(supplies) = std::fs::read_dir("/sys/class/power_supply") else { return false };
    // Going by what the battery does also works for a laptop that charges by USB and shows no
    // mains supply. The batteries of a mouse or a keyboard are the "Device" ones.
    supplies.flatten().any(|supply| {
        let read =
            |file: &str| std::fs::read_to_string(supply.path().join(file)).unwrap_or_default();
        read("type").trim() == "Battery"
            && read("scope").trim() != "Device"
            && read("status").trim() == "Discharging"
    })
}
