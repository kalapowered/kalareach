// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Not built yet.

use std::process::ExitCode;

fn not_yet() -> ExitCode {
    eprintln!("kr can't show sessions on Windows yet.");
    ExitCode::FAILURE
}

pub fn here() -> ExitCode {
    not_yet()
}

pub fn open(_session: &str) -> ExitCode {
    not_yet()
}

pub fn run(_args: &[String]) -> ExitCode {
    not_yet()
}

pub fn new(_args: &[String]) -> ExitCode {
    not_yet()
}

pub fn inside() -> bool {
    false
}
