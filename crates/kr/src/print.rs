// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `println!` and its sisters, in the place of those of the standard library. Those end the process
//! when nobody reads what it prints any more, such as `head` after its lines, or an ssh connection
//! that broke off. A command of `kr` finishes what it does all the same.

use std::fmt::Arguments;
use std::io::Write;

macro_rules! print {
    ($($words:tt)*) => { $crate::print::out(format_args!($($words)*)) };
}

macro_rules! println {
    () => { $crate::print::out(format_args!("\n")) };
    ($($words:tt)*) => { $crate::print::out(format_args!("{}\n", format_args!($($words)*))) };
}

macro_rules! eprint {
    ($($words:tt)*) => { $crate::print::err(format_args!($($words)*)) };
}

macro_rules! eprintln {
    ($($words:tt)*) => { $crate::print::err(format_args!("{}\n", format_args!($($words)*))) };
}

pub fn out(words: Arguments) {
    let _ = std::io::stdout().write_fmt(words);
}

pub fn err(words: Arguments) {
    let _ = std::io::stderr().write_fmt(words);
}
