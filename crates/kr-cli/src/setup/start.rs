//! The step that starts the host's daemon, and what setup reads of the machine to choose which
//! steps the course takes and which words the opening says.
//!
//! The facts of [`Machine`] choose which of those steps the course takes and which words say. No
//! refusal and no safety check rests on one of them: the commands that make a start refuse root and
//! a keyring host themselves.

use std::path::Path;

use kr_client::shown::Shown;

use super::course::Go;
use super::plan::{Outcome, Words};
use super::steps::{Call, Environment, Host, Surface, run_action};

/// What setup reads of the machine and the way the person is connected to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Machine {
    /// Whether the computer has a battery.
    pub battery: bool,
    /// Whether the person is in a desktop session: always on macOS, and on Linux where a display
    /// or a graphical session type is named.
    pub desktop: bool,
    /// Whether this shell was reached over SSH.
    pub remote: bool,
    /// The user's number, which an administrator can give to `loginctl` as it is.
    pub uid: u32,
}

impl Machine {
    /// Reads this machine.
    #[must_use]
    pub fn read() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let session_type = std::env::var("XDG_SESSION_TYPE").ok();
        Self {
            battery: battery_present(),
            // Named limit: the display variables are read as they stand, and a remote shell can set
            // them, so a session reached over SSH can read as a desktop.
            desktop: cfg!(target_os = "macos")
                || desktop_named(
                    set("DISPLAY"),
                    set("WAYLAND_DISPLAY"),
                    session_type.as_deref(),
                ),
            remote: set("SSH_CONNECTION") || set("SSH_TTY"),
            uid: kr_ipc::paths::current_uid(),
        }
    }
}

/// Whether the names a Linux session carries say that it is a desktop one.
#[must_use]
pub fn desktop_named(display: bool, wayland: bool, session_type: Option<&str>) -> bool {
    display || wayland || matches!(session_type, Some("x11" | "wayland" | "mir"))
}

/// Whether the power-supply folder `root` lists a battery that belongs to the computer: a supply of
/// the type `Battery` whose scope is not `Device` (a phone or a mouse on a cable).
#[must_use]
pub fn battery_in(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let said = |file: &str| {
            std::fs::read_to_string(entry.path().join(file))
                .ok()
                .map(|text| text.trim().to_owned())
        };
        said("type").as_deref() == Some("Battery") && said("scope").as_deref() != Some("Device")
    })
}

/// Whether the computer has a battery. The one place setup asks the system: the supply folder on
/// Linux, and on macOS `pmset -g batt`.
fn battery_present() -> bool {
    #[cfg(target_os = "linux")]
    {
        battery_in(Path::new("/sys/class/power_supply"))
    }
    #[cfg(target_os = "macos")]
    {
        battery_from(pmset_batt().as_deref())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Whether a Mac counts as a computer with a battery, from what `pmset -g batt` printed, or from no
/// text where the probe failed (it could not start, did not end in time or ended with a failure). A
/// probe that failed counts as a battery: the opening's line then says 'mains power only', which is
/// true on every computer.
#[must_use]
pub fn battery_from(probe: Option<&str>) -> bool {
    probe.is_none_or(|text| text.contains("InternalBattery"))
}

/// What `pmset -g batt` prints, read within five seconds. It is the one place setup starts an
/// outside program, with a fixed argument list.
#[cfg(target_os = "macos")]
fn pmset_batt() -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let reader = child
        .stdout
        .take()
        .and_then(|pipe| crate::child_output::collect(pipe, 8192, "battery answer").ok());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            // Its output is read only after a successful exit: what a failed tool prints says
            // nothing about a battery.
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet. It is ended and then looked at for
                // a short time more, never waited for without an end: a probe that does not end is
                // left, and the computer is taken to have a battery. Named limit: the short look
                // after the bound is a grace that the bound does not count.
                let _ = child.kill();
                let ended = Instant::now() + Duration::from_secs(1);
                while child.try_wait().is_ok_and(|status| status.is_none())
                    && Instant::now() < ended
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                return None;
            }
        }
    }
    reader.map(|reader| {
        String::from_utf8_lossy(&reader.finish(crate::child_output::GRACE).bytes).into_owned()
    })
}

/// Whether a daemon answers. The read makes the host's identity where none is recorded, so with no
/// identity, where no daemon has run, nothing is read. The identity is read here, at the step's own
/// time.
fn daemon_answers(surface: &dyn Surface) -> bool {
    !matches!(surface.identity(), Environment::Absent) && surface.invoke(&Call::PowerShow).ok
}

/// Starts the host's daemon with no session, where none answers yet.
pub(super) fn start_daemon(host: &Host, surface: &dyn Surface, go: Go) -> Outcome {
    if daemon_answers(surface) {
        return Outcome::AlreadyDone;
    }
    // A host that does not answer is the state that this step acts on: it starts the host, and its
    // own result says what happened.
    if host.macos && host.machine.remote {
        surface.say(&Shown::said(
            "Over SSH, the login keychain may be unavailable. If the start fails, run \
             `kr setup` in Terminal on the Mac.",
        ));
    }
    // A restart that fails shows what it printed, on both streams, before the step's own words.
    if run_action(surface, &Call::Restart, go).ok {
        Outcome::Done
    } else {
        // The first command is the restart that ran: only the second is an act still to do.
        Outcome::Failed(Words::naming(
            kr_client::shown!(
                "`{}` did not finish. Setup cannot tell whether KalaReach runs. Run `{}` to see why.",
                Call::Restart.retry(),
                Call::Restart.retry()
            ),
            [Call::Restart.retry()],
        ))
    }
}
