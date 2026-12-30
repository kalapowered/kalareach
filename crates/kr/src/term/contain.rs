// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal emulator reads whatever programs print. If it panics, one view starts over and the
//! process goes on. A panic anywhere else still ends the process, and what keeps it running starts
//! it again.

use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

/// Runs work on an emulator. Nothing if it panicked, and then what it worked on can't be trusted.
pub fn contained<T>(work: impl FnOnce() -> T) -> Option<T> {
    let before = CONTAINED.replace(true);
    let done = panic::catch_unwind(AssertUnwindSafe(work));
    CONTAINED.set(before);
    done.ok()
}

/// For a panic hook: this panic is one that `contained` catches, or the engine that runs plugins.
pub fn is_contained() -> bool {
    CONTAINED.get() || kr_engine::is_contained()
}

/// For a panic hook, as its last word.
pub fn abort_unless_contained() {
    if !is_contained() {
        std::process::abort();
    }
}

/// Set first, so that the hooks that are set later and call the one before them end this way.
pub fn set_hook() {
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |panic| {
        usual(panic);
        abort_unless_contained();
    }));
}
