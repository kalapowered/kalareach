// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr main --watch`: what Windows runs at logon. It does for the main process what launchd and
//! systemd do on other systems: starts it again when it dies, and when a new version takes over.

use crate::{paths, update};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

/// Not more often than this, so that one that can't start doesn't keep the computer busy.
const APART: Duration = Duration::from_secs(5);

/// This process stays as it was started, over every update, so it does as little as it can.
pub fn watch() -> ExitCode {
    loop {
        let started = Instant::now();
        // The installed version each time, which may be another than this one by now.
        let ended = Command::new(paths::this_kr()).args(["main", "--watched"]).status();
        match ended.ok().and_then(|status| status.code()) {
            // It was asked to end, or one is running already.
            Some(0) => return ExitCode::SUCCESS,
            Some(update::RESTART) => {}
            _ => std::thread::sleep(APART.saturating_sub(started.elapsed())),
        }
    }
}
