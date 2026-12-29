// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Not built yet: ConPTY and named pipes.

use crate::{Start, Started};
use std::io;
use std::process::ExitCode;

pub fn run() -> ExitCode {
    ExitCode::FAILURE
}

pub fn start(_start: &Start) -> io::Result<Started> {
    Err(io::ErrorKind::Unsupported.into())
}
