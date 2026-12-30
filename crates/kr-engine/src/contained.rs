// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Runs something whose panic is the end of one plugin and of nothing else.

use crate::Wrong;
use std::any::Any;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

pub fn contained<T>(work: impl FnOnce() -> T) -> Result<T, Wrong> {
    let before = CONTAINED.replace(true);
    let done = catch_unwind(AssertUnwindSafe(work));
    CONTAINED.set(before);
    done.map_err(|why| Wrong::Broke(words(&*why)))
}

fn words(why: &(dyn Any + Send)) -> String {
    let fixed = why.downcast_ref::<&str>().map(|words| (*words).to_owned());
    let words = fixed.or_else(|| why.downcast_ref::<String>().cloned());
    words.unwrap_or_else(|| "a panic".to_owned())
}

/// For a panic hook: this panic is caught, and ends only a plugin.
pub fn is_contained() -> bool {
    CONTAINED.get()
}
