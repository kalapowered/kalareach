// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a holder has to be told about the shell that it starts. It knows none by name.

use super::Start;
use crate::shells::{self, Shell};
use std::ffi::OsString;

pub fn describe(start: &mut Start) {
    start.shells = shells::names();
    let shell = Shell::reading(&start.shell.file_name().unwrap_or_default().to_string_lossy());
    start.title = Some(shell.name().to_owned());
    // Without an answer it starts as any program does.
    let Some(launch) = shell.launch(start) else { return };
    start.args = launch.args.into_iter().map(OsString::from).collect();
    for (name, value) in launch.env {
        start.env.retain(|(had, _)| !shells::same_variable(had, &name));
        start.env.push((name.into(), value.into()));
    }
}
