// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake so that a phone can reach it, with the system's own tool. The tool
//! ends by itself when the main process does, so a crash never leaves the computer awake for good.

use std::process::{Child, Command, Stdio};

const WHY: &str = "So that your phone can reach this computer";

/// Keeps the machine awake while this is alive.
pub struct Awake {
    tool: Child,
    #[cfg(target_os = "linux")]
    gnome: Gnome,
}

impl Awake {
    /// Whether the system still holds to it: a tool that isn't let in ends at once. To be asked now
    /// and then, as it also tells a desktop that has come up since.
    pub fn holds(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        self.gnome.tell();
        matches!(self.tool.try_wait(), Ok(None))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        end(&mut self.tool);
        #[cfg(target_os = "linux")]
        if let Some(tool) = &mut self.gnome.tool {
            end(tool);
        }
    }
}

/// What Linux's tools wait for ends when their input does.
fn end(tool: &mut Child) {
    drop(tool.stdin.take());
    let _ = tool.kill();
    let _ = tool.wait();
}

/// GNOME puts a computer to sleep by its own clock and doesn't ask systemd, so it is told too.
/// Whoever chooses to suspend still can. KDE goes by what systemd holds and needs nothing more.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Gnome {
    /// The login at the screen that was told. The next one knows nothing of it.
    login: String,
    tool: Option<Child>,
}

#[cfg(target_os = "linux")]
impl Gnome {
    fn tell(&mut self) {
        // SAFETY: getuid has no conditions.
        let me = unsafe { libc::getuid() }.to_string();
        let shown = Command::new("loginctl")
            .args(["show-user", &me, "--property=Display", "--value"])
            .output();
        // A question that gets no answer changes nothing.
        let Ok(shown) = shown else { return };
        if !shown.status.success() {
            return;
        }
        let login = String::from_utf8_lossy(&shown.stdout).trim().to_owned();
        let holds = self.tool.as_mut().is_some_and(|tool| matches!(tool.try_wait(), Ok(None)));
        if holds && login == self.login {
            return;
        }
        if let Some(mut old) = self.tool.take() {
            end(&mut old);
        }
        self.login = login;
        if self.login.is_empty() {
            return;
        }
        let mut tool = Command::new("gnome-session-inhibit");
        tool.args(["--inhibit", "suspend", "--app-id", "KalaReach", "--reason", WHY, "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.tool = tool.spawn().ok();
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
            .arg(format!("--why={WHY}"))
            .arg("cat")
            .stdin(Stdio::piped());
        tool
    } else {
        return None;
    };
    tool.stdout(Stdio::null()).stderr(Stdio::null());
    Some(Awake {
        tool: tool.spawn().ok()?,
        #[cfg(target_os = "linux")]
        gnome: Gnome::default(),
    })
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
