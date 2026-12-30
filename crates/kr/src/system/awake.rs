// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake so that a phone can reach it, with the system's own tool. The tool
//! ends by itself when the main process does, so a crash never leaves the computer awake for good.

use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(target_os = "linux")]
use std::{fs, time::Duration};

const WHY: &str = "So that your phone can reach this computer";

/// The tool that runs, for a restart that doesn't get to drop its `Awake`. 0 when there is none.
static TOOL: AtomicU32 = AtomicU32::new(0);

/// Ends the tool, just before this process becomes another version of `kr`. A Mac's tool waits for
/// the number of this process, which stays the same, so it would hold on for ever.
pub fn let_sleep() {
    let tool = TOOL.swap(0, Ordering::SeqCst);
    if tool != 0 {
        // SAFETY: plain system calls on a child of ours that nothing has waited for.
        unsafe {
            libc::kill(tool as libc::pid_t, libc::SIGKILL);
            libc::waitpid(tool as libc::pid_t, std::ptr::null_mut(), 0);
        }
    }
}

/// Keeps the machine awake while this is alive.
pub struct Awake {
    tool: Child,
    #[cfg(target_os = "linux")]
    gnome: Gnome,
    /// In WSL the tool holds the system open, and this keeps Windows awake.
    #[cfg(target_os = "linux")]
    windows: Option<Child>,
}

impl Awake {
    /// Whether the system still holds to it: a tool that isn't let in ends at once. To be asked now
    /// and then, as it also tells a desktop that has come up since.
    pub fn holds(&mut self) -> bool {
        // There is no desktop to tell in WSL, where this is asked every few seconds.
        #[cfg(target_os = "linux")]
        if super::wsl::distro().is_none() {
            self.gnome.tell();
        }
        let holds = matches!(self.tool.try_wait(), Ok(None));
        if !holds {
            // It has been waited for, so its number may be another's by now.
            TOOL.store(0, Ordering::SeqCst);
        }
        holds
    }

    /// Whether Windows is kept awake too, which only WSL asks for. A policy of Windows may forbid
    /// it, while the system is held open all the same.
    pub fn windows_holds(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if super::wsl::distro().is_some() {
            return self.windows.as_mut().is_some_and(|tool| matches!(tool.try_wait(), Ok(None)));
        }
        true
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        TOOL.store(0, Ordering::SeqCst);
        end(&mut self.tool);
        #[cfg(target_os = "linux")]
        if let Some(windows) = &mut self.windows {
            end(windows);
        }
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

/// How long GNOME's login screen waits for somebody before it puts the computer to sleep, out of
/// a phone's reach. `kr` can't hold that off without root, so it can only be said. `None` where it
/// doesn't happen after a restart.
#[cfg(target_os = "linux")]
pub fn login_screen_sleeps() -> Option<Duration> {
    let manager = fs::read_link("/etc/systemd/system/display-manager.service").ok()?;
    // GNOME never does it on a virtual machine.
    if !manager.file_name()?.to_str()?.starts_with("gdm")
        || super::service::quiet(Command::new("systemd-detect-virt").arg("--quiet"))
        || logs_in_by_itself()
    {
        return None;
    }
    let setting = |key| {
        let out = Command::new("gsettings")
            .args(["get", "org.gnome.settings-daemon.plugins.power", key])
            // What the login screen reads, and none of this person's own settings.
            .env("DCONF_PROFILE", "gdm")
            .env("XDG_CONFIG_HOME", "/nonexistent")
            .env("XDG_CURRENT_DESKTOP", "GNOME")
            .output()
            .ok()
            .filter(|out| out.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let sleeps = ["'suspend'", "'hibernate'", "'shutdown'"];
    if !sleeps.contains(&setting("sleep-inactive-ac-type")?.as_str()) {
        return None;
    }
    let seconds = setting("sleep-inactive-ac-timeout")?.parse().ok().filter(|&after| after > 0)?;
    Some(Duration::from_secs(seconds))
}

/// Then a restart never leaves it at the login screen.
#[cfg(target_os = "linux")]
fn logs_in_by_itself() -> bool {
    let files = ["/etc/gdm/custom.conf", "/etc/gdm3/custom.conf", "/etc/gdm3/daemon.conf"];
    files.iter().filter_map(|file| fs::read_to_string(file).ok()).any(|text| {
        text.lines().filter_map(|line| line.split_once('=')).any(|(key, value)| {
            key.trim() == "AutomaticLoginEnable" && value.trim().eq_ignore_ascii_case("true")
        })
    })
}

/// The caller looks with `on_battery_now` whether that is wanted. The Mac's tool sees to it too,
/// so that unplugging it takes effect at once.
pub fn keep_awake(on_battery: bool) -> Option<Awake> {
    #[cfg(target_os = "linux")]
    if super::wsl::distro().is_some() {
        return Some(Awake {
            tool: super::wsl::hold_open()?,
            gnome: Gnome::default(),
            windows: super::wsl::hold_awake(on_battery),
        });
    }
    let mine = std::process::id().to_string();
    let mut tool = if cfg!(target_os = "macos") {
        let mut tool = Command::new(super::tools::KEEPS_AWAKE);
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
    let tool = tool.spawn().ok()?;
    TOOL.store(tool.id(), Ordering::SeqCst);
    Some(Awake {
        tool,
        #[cfg(target_os = "linux")]
        gnome: Gnome::default(),
        #[cfg(target_os = "linux")]
        windows: None,
    })
}

/// A laptop that isn't plugged in.
pub fn on_battery_now() -> bool {
    if cfg!(target_os = "macos") {
        let said = Command::new("/usr/bin/pmset").args(["-g", "ps"]).output();
        let battery = |said: &[u8]| String::from_utf8_lossy(said).contains("'Battery Power'");
        return said.is_ok_and(|said| battery(&said.stdout));
    }
    // In WSL what is kept up isn't the computer's sleep alone: the script that keeps Windows awake
    // looks at the power itself.
    #[cfg(target_os = "linux")]
    if super::wsl::distro().is_some() {
        return false;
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
