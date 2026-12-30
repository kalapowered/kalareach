// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr setup`, which the install script runs, and `kr uninstall`, which takes it all away again.
//! Both are safe to run twice.

mod install;
mod next;
pub mod traces;
mod uninstall;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::show_version;

pub use install::{run, under_sudo};
pub use next::list;
#[cfg(target_os = "linux")]
pub use traces::lingers;
#[cfg(windows)]
pub use traces::note_check;
pub use uninstall::run as uninstall;

/// Says whether the person pressed Ctrl-C, without ending the program in the middle of a step.
mod interrupt {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ASKED: AtomicBool = AtomicBool::new(false);

    #[cfg(unix)]
    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    pub fn asked() -> bool {
        ASKED.load(Ordering::SeqCst)
    }

    /// Ctrl-C, Ctrl-Break, the window's close button, logoff and shutdown.
    #[cfg(windows)]
    unsafe extern "system" fn note(_: u32) -> i32 {
        ASKED.store(true, Ordering::SeqCst);
        1
    }

    /// From now on Ctrl-C only sets the flag.
    pub fn hold() {
        #[cfg(windows)]
        // SAFETY: the handler only stores to an atomic.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(note), 1);
        }
        #[cfg(unix)]
        for signal in SIGNALS {
            catch(signal);
        }
    }

    /// While the code is on the screen, Ctrl-C ends the pairing and not this, which still has to
    /// say what to type next.
    pub fn hold_ctrl_c() {
        #[cfg(windows)]
        hold();
        #[cfg(unix)]
        catch(libc::SIGINT);
    }

    #[cfg(unix)]
    fn catch(signal: libc::c_int) {
        extern "C" fn note(_: libc::c_int) {
            ASKED.store(true, Ordering::SeqCst);
        }
        // SAFETY: the handler only stores to an atomic, which is allowed in one.
        unsafe { libc::signal(signal, note as extern "C" fn(libc::c_int) as usize) };
    }

    /// Ctrl-C ends the program again.
    pub fn release() {
        #[cfg(windows)]
        // SAFETY: takes away the handler that `hold` added.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(note), 0);
        }
        #[cfg(unix)]
        for signal in SIGNALS {
            // SAFETY: this restores what every program starts with.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }
}
