// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr setup`, which the install script runs, and `kr uninstall`, which takes it all away again.
//! Both are safe to run twice.

mod install;
mod traces;
mod uninstall;

pub use install::run;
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

    /// From now on Ctrl-C only sets the flag.
    pub fn hold() {
        #[cfg(unix)]
        for signal in SIGNALS {
            extern "C" fn note(_: libc::c_int) {
                ASKED.store(true, Ordering::SeqCst);
            }
            // SAFETY: the handler only stores to an atomic, which is allowed in one.
            unsafe { libc::signal(signal, note as extern "C" fn(libc::c_int) as usize) };
        }
    }

    /// Ctrl-C ends the program again.
    pub fn release() {
        #[cfg(unix)]
        for signal in SIGNALS {
            // SAFETY: this restores what every program starts with.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }
}
